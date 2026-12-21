//! Google Calendar and Docs outbound checks: a Calendar write that invites, removes or alters
//! events with other people (or writes to a shared calendar, primary included), or a Docs update
//! that mentions someone, posts/replies to a comment, or edits a shared document, reaches other
//! people and is classified as `Outbound` whatever its tool's default class.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use url::Url;

use super::drive;
use super::oauth::read_limited;

const CALENDAR_API: &str = "https://www.googleapis.com/calendar/v3";
const DRIVE_API: &str = "https://www.googleapis.com/drive/v3";
/// Maximum ACL pages inspected before failing closed as shared.
const ACL_MAX_PAGES: usize = 20;
/// Docs batchUpdate request keys that mention someone or post/reply to comments.
const DOCS_OUTBOUND_REQUESTS: &[&str] = &[
    "insertPerson",
    "insertComment",
    "addCommentReply",
    "updateCommentPost",
];

fn same_email(a: &str, b: Option<&str>) -> bool {
    b.is_some_and(|want| a.trim().eq_ignore_ascii_case(want.trim()))
}

/// Checks untrusted caller-supplied attendee entries: never trusts a caller-set `self` flag.
fn caller_attendees_reach_others(list: Option<&Value>, owner_email: Option<&str>) -> bool {
    let Some(items) = list.and_then(|v| v.as_array()) else {
        return false;
    };
    items.iter().any(|item| match item {
        Value::String(s) => !s.trim().is_empty() && !same_email(s, owner_email),
        Value::Object(m) => match m.get("email").and_then(|v| v.as_str()) {
            Some(email) => !email.trim().is_empty() && !same_email(email, owner_email),
            None => true,
        },
        _ => true,
    })
}

/// Checks trusted Google Calendar API response attendees: compares email when present and honors
/// Google's `self: true` flag.
fn api_attendees_reach_others(list: Option<&Value>, owner_email: Option<&str>) -> bool {
    let Some(items) = list.and_then(|v| v.as_array()) else {
        return false;
    };
    items.iter().any(|item| match item {
        Value::Object(m) => {
            let is_self = m.get("self").and_then(|v| v.as_bool()) == Some(true);
            match m.get("email").and_then(|v| v.as_str()) {
                Some(email) if !email.trim().is_empty() => {
                    !(is_self || same_email(email, owner_email))
                }
                _ => !is_self,
            }
        }
        _ => true,
    })
}

/// Pure argument check for Google Calendar MCP writes: true when the call itself adds or removes
/// other attendees without needing an extra API lookup.
pub(crate) fn calendar_args_reach_others(
    tool: &str,
    args: &Value,
    owner_email: Option<&str>,
) -> bool {
    match tool {
        "create_event" => {
            caller_attendees_reach_others(args.get("attendees"), owner_email)
                || caller_attendees_reach_others(args.get("attendeeEmails"), owner_email)
        }
        "update_event" => {
            caller_attendees_reach_others(args.get("addedAttendees"), owner_email)
                || caller_attendees_reach_others(args.get("addedAttendeeEmails"), owner_email)
                || caller_attendees_reach_others(args.get("removedAttendeeEmails"), owner_email)
        }
        _ => false,
    }
}

/// Pure argument check for Google Docs MCP writes: true when `requests` mentions a person or posts
/// or updates a comment.
pub(crate) fn docs_args_reach_others(args: &Value) -> bool {
    let Some(requests) = args.get("requests").and_then(|v| v.as_array()) else {
        return false;
    };
    requests.iter().any(|req| {
        req.as_object()
            .is_some_and(|m| DOCS_OUTBOUND_REQUESTS.iter().any(|k| m.contains_key(*k)))
    })
}

/// Extracts nested recipient emails from Calendar attendee lists and Docs batchUpdate requests so
/// the approval sheet shows who is reached before any truncated raw JSON.
pub(crate) fn extract_recipients(args: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |s: &str| {
        let trimmed = s.trim();
        if !trimmed.is_empty() && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(trimmed)) {
            out.push(trimmed.to_string());
        }
    };
    for key in [
        "attendees",
        "attendeeEmails",
        "addedAttendees",
        "addedAttendeeEmails",
        "removedAttendeeEmails",
    ] {
        if let Some(items) = args.get(key).and_then(|v| v.as_array()) {
            for item in items {
                match item {
                    Value::String(s) => push(s),
                    Value::Object(m) => {
                        if let Some(email) = m.get("email").and_then(|v| v.as_str()) {
                            push(email);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if let Some(requests) = args.get("requests").and_then(|v| v.as_array()) {
        for req in requests {
            for ptr in [
                "/insertPerson/personProperties/email",
                "/insertComment/assigneeEmailAddress",
                "/addCommentReply/post/assigneeEmail",
                "/addCommentReply/assigneeEmail",
            ] {
                if let Some(email) = req.pointer(ptr).and_then(|v| v.as_str()) {
                    push(email);
                }
            }
        }
    }
    out
}

fn safe_segment(seg: &str) -> Result<&str> {
    if seg.is_empty()
        || seg == "."
        || seg == ".."
        || seg.chars().any(|c| c == '/' || c == '\\' || c.is_control())
    {
        bail!("invalid Google Calendar identifier");
    }
    Ok(seg)
}

fn api_url(base: &str, segments: &[&str], query: &[(&str, &str)]) -> Result<Url> {
    let mut u = Url::parse(base).context("bad Google API base")?;
    {
        let mut p = u
            .path_segments_mut()
            .map_err(|_| anyhow::anyhow!("bad Google API base"))?;
        p.pop_if_empty();
        for seg in segments {
            p.push(safe_segment(seg)?);
        }
    }
    if !query.is_empty() {
        let mut q = u.query_pairs_mut();
        for (k, v) in query {
            q.append_pair(k, v);
        }
    }
    Ok(u)
}

async fn calendar_get_json(http: &reqwest::Client, token: &str, url: Url) -> Result<Option<Value>> {
    let resp = http
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .context("reaching Google Calendar")?;
    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(super::remote::Unauthorized(None).into());
    }
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        let body = read_limited(resp, 64 * 1024).await.unwrap_or_default();
        let why = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(|m| m.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| status.to_string());
        bail!("Google Calendar refused: {why}");
    }
    let body = read_limited(resp, 256 * 1024).await?;
    let v: Value = serde_json::from_slice(&body).context("Google Calendar's answer is not JSON")?;
    Ok(Some(v))
}

/// Paginates through `calendars/{calendar_id}/acl` to check whether anyone other than the owner
/// (or the secondary calendar's own self-entry) has access. Fails closed if pagination exceeds
/// [`ACL_MAX_PAGES`].
async fn acl_has_others(
    http: &reqwest::Client,
    token: &str,
    api_base: &str,
    calendar_id: &str,
    owner_email: Option<&str>,
) -> Result<bool> {
    let mut page_token: Option<String> = None;
    for _ in 0..ACL_MAX_PAGES {
        let mut query = vec![("fields", "nextPageToken,items(scope)")];
        if let Some(ref pt) = page_token {
            query.push(("pageToken", pt.as_str()));
        }
        let url = api_url(api_base, &["calendars", calendar_id, "acl"], &query)?;
        let Some(acl) = calendar_get_json(http, token, url).await? else {
            return Ok(false);
        };
        let has_other = acl
            .get("items")
            .and_then(|v| v.as_array())
            .is_some_and(|items| {
                items.iter().any(|rule| {
                    let scope = rule.get("scope");
                    let kind = scope.and_then(|s| s.get("type")).and_then(|v| v.as_str());
                    let val = scope.and_then(|s| s.get("value")).and_then(|v| v.as_str());
                    match (kind, val) {
                        (Some("user"), Some(v)) => {
                            !same_email(v, owner_email)
                                && !v.trim().eq_ignore_ascii_case(calendar_id)
                        }
                        _ => true,
                    }
                })
            });
        if has_other {
            return Ok(true);
        }
        match acl
            .get("nextPageToken")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(next) => page_token = Some(next.to_string()),
            None => return Ok(false),
        }
    }
    Ok(true)
}

async fn event_has_others(
    http: &reqwest::Client,
    token: &str,
    api_base: &str,
    calendar_id: &str,
    event_id: &str,
    owner_email: Option<&str>,
) -> Result<bool> {
    let ev_url = api_url(
        api_base,
        &["calendars", calendar_id, "events", event_id],
        &[("fields", "attendees(email,self),organizer(email,self)")],
    )?;
    let Some(ev) = calendar_get_json(http, token, ev_url).await? else {
        return Ok(false);
    };
    if api_attendees_reach_others(ev.get("attendees"), owner_email) {
        return Ok(true);
    }
    if let Some(org) = ev.get("organizer").and_then(|v| v.as_object())
        && org.get("self").and_then(|v| v.as_bool()) != Some(true)
    {
        match org.get("email").and_then(|v| v.as_str()) {
            Some(email)
                if !same_email(email, owner_email)
                    && !email.trim().eq_ignore_ascii_case(calendar_id) =>
            {
                return Ok(true);
            }
            _ => {}
        }
    }
    Ok(false)
}

/// Whether a Google Calendar MCP write reaches other people (explicit attendees, a shared
/// calendar—primary included—or an existing event with other attendees/organizer).
pub async fn calendar_reaches_others(
    http: &reqwest::Client,
    token: &str,
    owner_email: Option<&str>,
    tool: &str,
    args: &Value,
) -> Result<bool> {
    calendar_reaches_others_at(http, token, CALENDAR_API, owner_email, tool, args).await
}

pub(crate) async fn calendar_reaches_others_at(
    http: &reqwest::Client,
    token: &str,
    api_base: &str,
    owner_email: Option<&str>,
    tool: &str,
    args: &Value,
) -> Result<bool> {
    if !matches!(tool, "create_event" | "update_event" | "delete_event") {
        return Ok(false);
    }
    if calendar_args_reach_others(tool, args, owner_email) {
        return Ok(true);
    }
    let calendar_id = args
        .get("calendarId")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("primary");
    let event_id = matches!(tool, "update_event" | "delete_event")
        .then(|| {
            args.get("eventId")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .flatten();

    let entry_url = api_url(
        api_base,
        &["users", "me", "calendarList", calendar_id],
        &[("fields", "accessRole")],
    )?;
    let entry = calendar_get_json(http, token, entry_url).await?;
    let check_acl = match entry {
        Some(ref e) if e.get("accessRole").and_then(|v| v.as_str()) != Some("owner") => {
            return Ok(true);
        }
        Some(_) => true,
        None => false,
    };

    match (check_acl, event_id) {
        (true, Some(ev_id)) => {
            let (acl, ev) = tokio::join!(
                acl_has_others(http, token, api_base, calendar_id, owner_email),
                event_has_others(http, token, api_base, calendar_id, ev_id, owner_email)
            );
            Ok(acl? || ev?)
        }
        (true, None) => acl_has_others(http, token, api_base, calendar_id, owner_email).await,
        (false, Some(ev_id)) => {
            event_has_others(http, token, api_base, calendar_id, ev_id, owner_email).await
        }
        (false, None) => Ok(false),
    }
}

/// Whether a Google Docs MCP write reaches other people (person mentions, comments/replies, or
/// editing a shared document). When the account's granted scopes cannot inspect Drive sharing
/// metadata, conservatively treats the write as outbound.
pub async fn docs_reaches_others(
    http: &reqwest::Client,
    token: &str,
    can_check_drive_meta: bool,
    tool: &str,
    args: &Value,
) -> Result<bool> {
    docs_reaches_others_at(http, token, DRIVE_API, can_check_drive_meta, tool, args).await
}

pub(crate) async fn docs_reaches_others_at(
    http: &reqwest::Client,
    token: &str,
    drive_api_base: &str,
    can_check_drive_meta: bool,
    tool: &str,
    args: &Value,
) -> Result<bool> {
    if tool != "update_doc" {
        return Ok(false);
    }
    if docs_args_reach_others(args) {
        return Ok(true);
    }
    if !can_check_drive_meta {
        return Ok(true);
    }
    if let Some(doc_id) = args
        .get("documentId")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return drive::file_seen_by_others_at(http, token, drive_api_base, doc_id).await;
    }
    Ok(false)
}
