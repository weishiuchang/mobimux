//! What the Connections page asks of the gateway, over the page's secure channel, and the
//! answers: the gateway's state after every change, or an error.

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::{Value, json};
use webauthn_rs::prelude::PublicKeyCredential;

use super::{Answer, CALLBACK_PATH, Class, GoogleChoices, GoogleSetup, Grant, oauth, vault};
use crate::app::App;

/// A connection to make, as the page names it.
#[derive(Debug, Deserialize)]
pub struct Named {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Req {
    /// The whole state, for the Connections page as it opens: lists the agents' own servers again
    /// when that was a while ago.
    Open,
    /// The whole state, after a change.
    State,
    /// The newest `limit` calls in the log.
    Log {
        limit: usize,
    },
    /// Starts a passkey prompt whose PRF output unlocks (or makes) the vault.
    VaultStart,
    VaultFinish {
        step: String,
        credential: Box<PublicKeyCredential>,
        /// The PRF output, base64url.
        prf: String,
    },
    AddGoogle {
        client_id: String,
        client_secret: String,
        #[serde(default)]
        gmail: Option<Named>,
        #[serde(default)]
        drive: Option<Named>,
        #[serde(default)]
        calendar: Option<Named>,
        #[serde(default)]
        docs: Option<Named>,
    },
    AddGoogleServices {
        account: String,
        #[serde(default)]
        gmail: Option<Named>,
        #[serde(default)]
        drive: Option<Named>,
        #[serde(default)]
        calendar: Option<Named>,
        #[serde(default)]
        docs: Option<Named>,
    },
    /// Adds Alarm Sync, through the `alarm-sync` command mobimux finds on this machine.
    AddAlarmSync,
    /// The Alarm Sync group this machine's peer is in: answered with `gateway_alarm_sync_group`.
    AlarmSyncGroup,
    /// Moves this machine's Alarm Sync peer to another group: answered as `AlarmSyncGroup` is.
    MoveAlarmSync {
        group: String,
    },
    AddRemote {
        name: String,
        #[serde(default)]
        description: String,
        url: String,
        #[serde(default)]
        client_id: Option<String>,
        #[serde(default)]
        client_secret: Option<String>,
    },
    /// Starts signing in to an account: answered with the address to open.
    SignIn {
        account: String,
    },
    /// The browser came back from signing in.
    SignedIn {
        state: String,
        code: String,
        /// The answer's `iss` (RFC 9207), when the server named itself.
        #[serde(default)]
        iss: Option<String>,
    },
    SignInFailed {
        state: String,
        #[serde(default)]
        error: String,
    },
    Grant {
        connection: String,
        class: Class,
        grant: Grant,
    },
    Class {
        connection: String,
        tool: String,
        class: Option<Class>,
    },
    Offer {
        connection: String,
        agent: String,
        on: Option<bool>,
    },
    Describe {
        connection: String,
        description: String,
    },
    Reload {
        connection: String,
    },
    Remove {
        connection: String,
    },
    Answer {
        id: String,
        answer: Answer,
    },
    Register {
        agent: String,
    },
    Unregister {
        agent: String,
    },
    /// Lists the agents' own servers again now.
    Routes,
}

/// Who asks, and the passkey steps their channel started.
pub struct Ctx {
    pub who: String,
    pub origin: String,
    pub device: String,
    pub steps: Arc<Mutex<Vec<String>>>,
}

fn failed(e: anyhow::Error) -> Value {
    json!({"t": "gateway_error", "text": format!("{e:#}")})
}

/// Answers request `id`: the state after it, or what to do next.
pub async fn handle(app: Arc<App>, ctx: Ctx, id: u64, req: Req) -> Value {
    let mut v = match run(&app, &ctx, req).await {
        Ok(v) => v,
        Err(e) => failed(e),
    };
    v["id"] = json!(id);
    v
}

async fn run(app: &Arc<App>, ctx: &Ctx, req: Req) -> Result<Value> {
    let gw = &app.gateway;
    let redirect = format!("{}{CALLBACK_PATH}", ctx.origin);
    match req {
        Req::Open => {
            let g = gw.clone();
            tokio::spawn(async move { g.refresh_routes(false).await });
        }
        Req::State => {}
        Req::Log { limit } => return Ok(gw.log(limit)),
        Req::VaultStart => {
            let (step, options) = app.auth.login_start(&ctx.who, &ctx.origin)?;
            let mut steps = ctx.steps.lock().unwrap_or_else(|e| e.into_inner());
            // A page that starts many and finishes none keeps only its latest.
            if steps.len() >= 4 {
                steps.remove(0);
            }
            steps.push(step.clone());
            return Ok(
                json!({"t": "gateway_vault_options", "step": step, "options": options, "prf": vault::PRF_SALT}),
            );
        }
        Req::VaultFinish {
            step,
            credential,
            prf,
        } => {
            let mine = {
                let mut steps = ctx.steps.lock().unwrap_or_else(|e| e.into_inner());
                let at = steps.iter().position(|s| *s == step);
                at.map(|i| steps.remove(i)).is_some()
            };
            if !mine {
                bail!("That passkey step has ended: try again.");
            }
            let prf = URL_SAFE_NO_PAD
                .decode(prf.trim_end_matches('='))
                .context("the passkey's secret is not readable")?;
            let key =
                app.auth
                    .login_finish(&ctx.who, &ctx.origin, &step, &credential, &ctx.device)?;
            if gw.offer_prf(&key, &prf, true)? == vault::Offered::NotWrapped {
                bail!(
                    "This device's passkey does not unlock your connections yet. Unlock them once on a device whose passkey does: this one is added then."
                );
            }
        }
        Req::AddGoogle {
            client_id,
            client_secret,
            gmail,
            drive,
            calendar,
            docs,
        } => {
            let account = gw.add_google(GoogleSetup {
                client_id,
                client_secret,
                services: GoogleChoices {
                    gmail: gmail.map(|n| (n.name, n.description)),
                    drive: drive.map(|n| (n.name, n.description)),
                    calendar: calendar.map(|n| (n.name, n.description)),
                    docs: docs.map(|n| (n.name, n.description)),
                },
            })?;
            let url = gw.sign_in(&account, &redirect, &ctx.device).await?;
            return Ok(json!({"t": "gateway_sign_in", "url": url}));
        }
        Req::AddGoogleServices {
            account,
            gmail,
            drive,
            calendar,
            docs,
        } => {
            let account = gw.add_google_services(
                &account,
                GoogleChoices {
                    gmail: gmail.map(|n| (n.name, n.description)),
                    drive: drive.map(|n| (n.name, n.description)),
                    calendar: calendar.map(|n| (n.name, n.description)),
                    docs: docs.map(|n| (n.name, n.description)),
                },
            )?;
            let url = gw.sign_in(&account, &redirect, &ctx.device).await?;
            return Ok(json!({"t": "gateway_sign_in", "url": url}));
        }
        Req::AlarmSyncGroup => {
            let group = gw
                .alarm_sync_group(crate::procs::find_program(super::alarms::COMMAND))
                .await?;
            return Ok(json!({"t": "gateway_alarm_sync_group", "group": group}));
        }
        Req::MoveAlarmSync { group } => {
            let group = gw
                .move_alarm_sync(crate::procs::find_program(super::alarms::COMMAND), &group)
                .await?;
            return Ok(json!({"t": "gateway_alarm_sync_group", "group": group}));
        }
        Req::AddAlarmSync => {
            let command =
                crate::procs::find_program(super::alarms::COMMAND).with_context(|| {
                    format!(
                        "There is no {} command on this machine.",
                        super::alarms::COMMAND
                    )
                })?;
            gw.add_alarm_sync(command).await?;
        }
        Req::AddRemote {
            name,
            description,
            url,
            client_id,
            client_secret,
        } => {
            let client = client_id
                .filter(|c| !c.trim().is_empty())
                .map(|c| oauth::Client {
                    client_id: c.trim().to_string(),
                    client_secret: client_secret.filter(|s| !s.trim().is_empty()),
                });
            let account = gw
                .add_remote(name.trim(), &description, &url, client, &redirect)
                .await?;
            if let Some(account) = account {
                let url = gw.sign_in(&account, &redirect, &ctx.device).await?;
                return Ok(json!({"t": "gateway_sign_in", "url": url}));
            }
        }
        Req::SignIn { account } => {
            let url = gw.sign_in(&account, &redirect, &ctx.device).await?;
            return Ok(json!({"t": "gateway_sign_in", "url": url}));
        }
        Req::SignedIn { state, code, iss } => {
            // The page hears at once; the tools follow (each listing can take a while).
            let names = gw
                .finish_sign_in(&state, &code, iss.as_deref(), &ctx.device)
                .await?;
            let gw = gw.clone();
            tokio::spawn(async move {
                for name in names {
                    gw.reload_tools(&name).await;
                }
            });
        }
        Req::SignInFailed { state, error } => {
            gw.abandon_sign_in(&state, &ctx.device);
            let error: String = error.chars().take(200).collect();
            bail!(
                "The sign-in did not finish{}.",
                if error.is_empty() {
                    String::new()
                } else {
                    format!(": {error}")
                }
            );
        }
        Req::Grant {
            connection,
            class,
            grant,
        } => gw.set_grant(&connection, class, grant)?,
        Req::Class {
            connection,
            tool,
            class,
        } => gw.set_class(&connection, &tool, class)?,
        Req::Offer {
            connection,
            agent,
            on,
        } => gw.set_offered(&connection, &agent, on)?,
        Req::Describe {
            connection,
            description,
        } => gw.set_description(&connection, &description)?,
        Req::Reload { connection } => gw.reload_tools(&connection).await,
        Req::Remove { connection } => gw.remove(&connection).await?,
        Req::Answer { id, answer } => gw.answer(&id, answer)?,
        Req::Register { agent } => gw.register(&agent).await?,
        Req::Unregister { agent } => gw.unregister(&agent).await?,
        Req::Routes => gw.refresh_routes(true).await,
    }
    let passkey = app.auth.key_of(&ctx.device).map(|(id, _)| id);
    Ok(gw.state(passkey.as_deref()))
}
