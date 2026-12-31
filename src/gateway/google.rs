//! Which Google Calendar and Docs writes reach other people, and so are `Outbound` whatever their
//! tool's default class: a Calendar write on another calendar than the owner's main one, that adds
//! or removes attendees, or on an event with other people; a Docs update that mentions someone,
//! posts or replies to a comment, or edits a shared document.

use serde_json::Value;

use super::remote;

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

/// Checks the attendees in Google's own answer: compares email when present and honors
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

/// Whether a Calendar call's arguments name the owner's main calendar, as leaving it out does.
fn on_main_calendar(args: &Value, owner_email: Option<&str>) -> bool {
    match args.get("calendarId") {
        None | Some(Value::Null) => true,
        Some(id) => id.as_str().map(str::trim).is_some_and(|id| {
            id.is_empty() || id.eq_ignore_ascii_case("primary") || same_email(id, owner_email)
        }),
    }
}

/// Whether a Calendar write's arguments alone say it reaches other people: it adds or removes other
/// attendees, or is on another calendar than the owner's main one. Google's server does not say who
/// sees a calendar, so any other counts as shared.
pub(crate) fn calendar_args_reach_others(
    tool: &str,
    args: &Value,
    owner_email: Option<&str>,
) -> bool {
    let attendees: &[&str] = match tool {
        "create_event" => &["attendees", "attendeeEmails"],
        "update_event" => &[
            "addedAttendees",
            "addedAttendeeEmails",
            "removedAttendeeEmails",
        ],
        "delete_event" => &[],
        _ => return false,
    };
    !on_main_calendar(args, owner_email)
        || attendees
            .iter()
            .any(|key| caller_attendees_reach_others(args.get(key), owner_email))
}

/// The arguments that ask for the event a Calendar write changes; None when it changes none.
pub(crate) fn changed_event(tool: &str, args: &Value) -> Option<Value> {
    if !matches!(tool, "update_event" | "delete_event") {
        return None;
    }
    let mut ask = serde_json::Map::new();
    ask.insert("eventId".into(), args.get("eventId")?.clone());
    if let Some(calendar) = args.get("calendarId") {
        ask.insert("calendarId".into(), calendar.clone());
    }
    Some(Value::Object(ask))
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

/// Whether an event, as `get_event` gives it, is the owner's alone: they organize it, and nobody
/// else attends. Only a clear answer counts.
pub(crate) fn only_owners_event(answer: &Value, owner_email: Option<&str>) -> bool {
    let Some(event) = remote::structured(answer) else {
        return false;
    };
    let organizer = &event["organizer"];
    let own = organizer["self"] == true
        || organizer["email"]
            .as_str()
            .is_some_and(|e| same_email(e, owner_email));
    own && !api_attendees_reach_others(event.get("attendees"), owner_email)
}
