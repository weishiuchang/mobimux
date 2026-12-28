//! Alarm Sync as a native connection: the owner's alarms and timers in Google Clock on their
//! phones and tablets, which Alarm Sync keeps in step, through its `alarm-sync` command on this
//! machine. Each tool is one run of the command; it holds no secret, so it needs no sign-in.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// The program the connection runs: the page looks for it on `PATH` to add the connection, and
/// to read or move the group before it is added.
pub const COMMAND: &str = "alarm-sync";
/// The longest group name Alarm Sync keeps, in characters.
pub const GROUP_MAX: usize = 32;
/// What the agents read about the connection until the owner describes it otherwise.
pub const DESCRIPTION: &str = "The owner's alarms and timers in Google Clock on their phones and \
                               tablets, kept in step by Alarm Sync.";
/// How long one run may take: a change waits up to 10 s for the devices' answers, a stop about
/// as long.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// The most read of each of the command's outputs.
const OUTPUT_MAX: usize = 256 * 1024;

fn tool(
    name: &str,
    title: &str,
    description: &str,
    read_only: bool,
    destructive: bool,
    schema: Value,
) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": schema,
        "annotations": {
            "title": title,
            "readOnlyHint": read_only,
            "destructiveHint": destructive,
            "openWorldHint": false,
        },
    })
}

fn id_only(description: &str) -> Value {
    json!({
        "type": "object",
        "properties": {"id": {"type": "string", "description": description}},
        "required": ["id"],
    })
}

/// The tools, as MCP lists them.
pub fn tools() -> &'static [Value] {
    static TOOLS: std::sync::LazyLock<Vec<Value>> = std::sync::LazyLock::new(make_tools);
    &TOOLS
}

fn make_tools() -> Vec<Value> {
    let device = json!({
        "type": "string",
        "description": "The device it belongs to, by its name as status shows it. Default: \
                        none, so that the devices at home hold it.",
    });
    let label = json!({"type": "string", "description": "Its label in Clock."});
    let none = json!({"type": "object", "properties": {}});
    vec![
        tool(
            "status",
            "Show the alarms and timers",
            "Shows the owner's Alarm Sync group as last heard: each device (together, that is \
             at home, or apart), what rings now, and every armed alarm and running or paused \
             timer, each with its id, its time, the device it belongs to, and which devices' \
             Clock holds it (✓) or hasn't confirmed it yet (?).",
            true,
            false,
            none.clone(),
        ),
        tool(
            "ping",
            "Ask every device to answer",
            "Asks every device in the group to answer now, then shows the group as status \
             does. It wakes the devices: use status unless what it shows looks out of date.",
            true,
            false,
            none,
        ),
        tool(
            "set_alarm",
            "Set an alarm",
            "Sets and arms an alarm in Google Clock. With no device, the devices at home \
             hold it, each ringing for it while at home; with a device, it is that device's \
             own, ringing wherever it is, and the devices with it hold copies. Answers with \
             the alarm's id and which devices' Clock holds it. A failure that names an id \
             (no device has confirmed it yet) still made the alarm: check status before \
             setting it again.",
            false,
            false,
            json!({
                "type": "object",
                "properties": {
                    "time": {
                        "type": "string",
                        "description": "When it rings: 24-hour HH:MM, for example \"06:45\".",
                    },
                    "days": {
                        "type": "string",
                        "description": "The days it repeats on: \"daily\", \"weekdays\", \
                                        \"weekends\", or days and ranges such as \"mon-fri\" \
                                        or \"mon,wed,fri\". Default: once, the next time the \
                                        clock shows that time.",
                    },
                    "label": label,
                    "device": device,
                },
                "required": ["time"],
            }),
        ),
        tool(
            "arm_alarm",
            "Arm an alarm",
            "Arms a disarmed alarm again, by the id an earlier answer gave, and answers with \
             which devices' Clock holds it.",
            false,
            false,
            id_only("The alarm's id."),
        ),
        tool(
            "disarm_alarm",
            "Disarm an alarm",
            "Disarms an alarm by its id: it rings on no device until armed again, and leaves \
             status's list.",
            false,
            false,
            id_only("The alarm's id, from status."),
        ),
        tool(
            "delete_alarm",
            "Delete an alarm",
            "Deletes an alarm by its id: the copies go from every device's Clock, and the \
             device it belongs to switches it off.",
            false,
            true,
            id_only("The alarm's id, from status."),
        ),
        tool(
            "start_timer",
            "Start a timer",
            "Starts a timer in Google Clock, held as set_alarm holds alarms. Answers with the \
             timer's id and which devices run it. A failure that names an id still started \
             the timer: check status before starting it again.",
            false,
            false,
            json!({
                "type": "object",
                "properties": {
                    "length": {
                        "type": "string",
                        "description": "How long it runs: for example \"10m\", \"90s\", \
                                        \"1h30m\", \"25:00\" or \"1:30:00\".",
                    },
                    "label": label,
                    "device": device,
                },
                "required": ["length"],
            }),
        ),
        tool(
            "pause_timer",
            "Pause a timer",
            "Pauses a running timer on every device, by its id.",
            false,
            false,
            id_only("The timer's id, from status."),
        ),
        tool(
            "resume_timer",
            "Resume a timer",
            "Resumes a paused timer on every device, by its id.",
            false,
            false,
            id_only("The timer's id, from status."),
        ),
        tool(
            "cancel_timer",
            "Cancel a timer",
            "Ends a timer on every device, by its id.",
            false,
            true,
            id_only("The timer's id, from status."),
        ),
        tool(
            "stop_ringing",
            "Stop ringing",
            "Stops what rings: with no device, every ring on the devices at home; with a \
             device, that device's rings, wherever it is. Answers with what still rings.",
            false,
            false,
            json!({
                "type": "object",
                "properties": {
                    "device": {
                        "type": "string",
                        "description": "The device to quiet, by its name as status shows it. \
                                        Default: every device at home.",
                    },
                },
            }),
        ),
    ]
}

/// Gets the command line for a call: the verb, then each option given with its value, then
/// `--` and the verb's argument, so that no value is read as an option whatever it holds.
/// Fails, without running anything, when a required argument is missing.
pub fn command_line(tool: &str, args: &Value) -> Result<Vec<String>> {
    let text = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    let need = |key: &str| text(key).with_context(|| format!("{key} is required, as text"));
    let (verb, options, arg): (&str, &[(&str, &str)], Option<&str>) = match tool {
        "status" => ("status", &[], None),
        "ping" => ("ping", &[], None),
        "set_alarm" => (
            "alarm",
            &[
                ("--days", "days"),
                ("--label", "label"),
                ("--device", "device"),
            ],
            Some(need("time")?),
        ),
        "arm_alarm" => ("on", &[], Some(need("id")?)),
        "disarm_alarm" => ("off", &[], Some(need("id")?)),
        "delete_alarm" => ("delete", &[], Some(need("id")?)),
        "start_timer" => (
            "timer",
            &[("--label", "label"), ("--device", "device")],
            Some(need("length")?),
        ),
        "pause_timer" => ("pause", &[], Some(need("id")?)),
        "resume_timer" => ("resume", &[], Some(need("id")?)),
        "cancel_timer" => ("cancel", &[], Some(need("id")?)),
        "stop_ringing" => ("stop", &[("--device", "device")], None),
        _ => bail!("Alarm Sync has no tool {tool}."),
    };
    let mut words = vec![verb.to_string()];
    for (option, key) in options {
        match args.get(*key) {
            None | Some(Value::Null) => {}
            Some(Value::String(_)) => {
                if let Some(value) = text(key) {
                    words.push(option.to_string());
                    words.push(value.to_string());
                }
            }
            Some(_) => bail!("{key} must be text"),
        }
    }
    if let Some(arg) = arg {
        words.push("--".into());
        words.push(arg.into());
    }
    Ok(words)
}

/// Runs one call through `command`, and gives its result as MCP's `tools/call` does: what the
/// command printed, failed (`isError`) when it exits with anything but 0.
pub async fn call(command: &Path, tool: &str, args: &Value) -> Result<Value> {
    let words = command_line(tool, args)?;
    run(command, &words, TIMEOUT).await
}

/// Checks that `command` reaches its group, as when the connection is added.
pub async fn check(command: &Path) -> Result<()> {
    let (ok, out, err) = exec(command, &["status".to_string()], TIMEOUT).await?;
    if !ok {
        bail!("{COMMAND} status failed: {}", printed(&out, &err));
    }
    Ok(())
}

/// Gets the Alarm Sync group that `command`'s peer, on this machine, is in: the first line it
/// prints. A warning on its error output, such as a time zone it couldn't read, is no part of it.
pub async fn group(command: &Path) -> Result<String> {
    let (ok, out, err) = exec(command, &["group".to_string()], TIMEOUT).await?;
    let name = out.lines().next().unwrap_or("").trim();
    if !ok || name.is_empty() {
        bail!("{COMMAND} group failed: {}", printed(&out, &err));
    }
    Ok(name.to_string())
}

/// Moves `command`'s peer, on this machine, to the Alarm Sync group `name`, and returns the
/// group's name as the peer keeps it: trimmed. The command succeeds only once the peer is in it.
/// The devices stay in the group it leaves.
pub async fn move_group(command: &Path, name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > GROUP_MAX {
        bail!("A group's name is 1 to {GROUP_MAX} characters.");
    }
    let words = ["group".to_string(), "--".to_string(), name.to_string()];
    let (ok, out, err) = exec(command, &words, TIMEOUT).await?;
    if !ok {
        bail!("{COMMAND} group failed: {}", printed(&out, &err));
    }
    Ok(name.to_string())
}
/// Reads one of the command's outputs to its end, failing as soon as it passes [`OUTPUT_MAX`].
async fn capped(output: impl tokio::io::AsyncRead + Unpin) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut read = Vec::new();
    output
        .take(OUTPUT_MAX as u64 + 1)
        .read_to_end(&mut read)
        .await?;
    if read.len() > OUTPUT_MAX {
        bail!("{COMMAND} printed more than {OUTPUT_MAX} bytes");
    }
    Ok(read)
}

/// Runs `command` with `words`, with no shell and nothing on its input, killing it after
/// `timeout` or when the call is dropped, and gets whether it succeeded, what it printed, and
/// what it said on its error output. Fails if it can't be started, takes too long, or prints more
/// than [`OUTPUT_MAX`] on either.
async fn exec(
    command: &Path,
    words: &[String],
    timeout: Duration,
) -> Result<(bool, String, String)> {
    let mut child = tokio::process::Command::new(command)
        .args(words)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("could not run {}", command.display()))?;
    let out = child.stdout.take().context("no output")?;
    let err = child.stderr.take().context("no error output")?;
    let ran = async {
        // The first output to pass its limit ends the run, rather than the other waiting on a
        // command blocked writing the first.
        let (o, e) = tokio::try_join!(capped(out), capped(err))?;
        anyhow::Ok((child.wait().await?, o, e))
    };
    let (status, o, e) = tokio::time::timeout(timeout, ran)
        .await
        .with_context(|| format!("{COMMAND} took longer than {} s", timeout.as_secs()))??;
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    Ok((status.success(), text(&o), text(&e)))
}

/// Gets what a run printed, then what it said on its error output, each trimmed.
fn printed(out: &str, err: &str) -> String {
    [out.trim_end(), err.trim()]
        .into_iter()
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Runs `command` with `words` as [`exec`] does, and gets the call's result: what it printed and
/// said, as a failed call's result when it exits with anything but 0.
async fn run(command: &Path, words: &[String], timeout: Duration) -> Result<Value> {
    let (ok, out, err) = exec(command, words, timeout).await?;
    let text = printed(&out, &err);
    if ok {
        Ok(json!({"content": [{"type": "text", "text": text}]}))
    } else {
        Ok(super::error_result(text))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    fn line(tool: &str, args: Value) -> Result<Vec<String>> {
        command_line(tool, &args)
    }

    #[test]
    fn every_tool_has_its_command_line() {
        let names: Vec<&str> = tools()
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        for name in names {
            let args = json!({"time": "06:45", "length": "10m", "id": "k7q"});
            assert!(line(name, args).is_ok(), "{name} has no command line");
        }
        assert!(line("make_coffee", json!({})).is_err());
    }

    #[test]
    fn values_go_after_their_option_and_the_argument_after_two_dashes() {
        assert_eq!(
            line(
                "set_alarm",
                json!({"time": "06:45", "days": "mon-fri", "label": "--device", "device": "Tab"})
            )
            .unwrap(),
            [
                "alarm", "--days", "mon-fri", "--label", "--device", "--device", "Tab", "--",
                "06:45"
            ]
        );
        assert_eq!(
            line("arm_alarm", json!({"id": "--peer"})).unwrap(),
            ["on", "--", "--peer"]
        );
        assert_eq!(line("status", json!({})).unwrap(), ["status"]);
        assert_eq!(
            line("stop_ringing", json!({"device": "Phone"})).unwrap(),
            ["stop", "--device", "Phone"]
        );
    }

    #[test]
    fn empty_options_are_left_out_and_missing_arguments_refused() {
        assert_eq!(
            line(
                "start_timer",
                json!({"length": "10m", "label": " ", "device": ""})
            )
            .unwrap(),
            ["timer", "--", "10m"]
        );
        let e = line("set_alarm", json!({"days": "daily"})).unwrap_err();
        assert!(e.to_string().contains("time is required"), "{e}");
        assert!(line("cancel_timer", json!({"id": 7})).is_err());
        let e = line(
            "set_alarm",
            json!({"time": "07:00", "days": ["mon", "fri"]}),
        )
        .unwrap_err();
        assert!(e.to_string().contains("days must be text"), "{e}");
        assert_eq!(
            line("set_alarm", json!({"time": "07:00", "device": null})).unwrap(),
            ["alarm", "--", "07:00"]
        );
    }

    /// A folder a test made, removed when the test ends.
    pub struct Scratch(pub std::path::PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Makes a stand-in for the command, a shell script with `body`, in a new folder only this
    /// user can reach, since the test runs what it holds.
    pub fn stand_in(body: &str) -> (Scratch, std::path::PathBuf) {
        use std::os::unix::fs::DirBuilderExt;
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::path::PathBuf::from("/tmp")
            .join(format!("mobimux-test-alarms-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let path = dir.join(COMMAND);
        // Written by a child of its own: a script this process held open for writing could be
        // inherited by a command another test forks meanwhile, and running it would then fail
        // with "text file busy".
        let wrote = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "printf '#!/bin/sh\\n%s\\n' \"$1\" > \"$2\" && chmod 700 \"$2\"",
            ])
            .args(["sh", body])
            .arg(&path)
            .status()
            .unwrap();
        assert!(wrote.success());
        (Scratch(dir), path)
    }

    fn text_of(v: &Value) -> &str {
        v.pointer("/content/0/text")
            .and_then(Value::as_str)
            .unwrap()
    }

    #[tokio::test]
    async fn what_it_prints_is_the_result_and_a_failure_says_why() {
        let (_dir, ok) = stand_in("echo \"$@\"");
        let v = call(&ok, "set_alarm", &json!({"time": "06:45", "label": "a b"}))
            .await
            .unwrap();
        assert_eq!(text_of(&v), "alarm --label a b -- 06:45");
        assert_eq!(v.get("isError"), None);
        let (_dir, bad) = stand_in("echo 'k7q: no such alarm' >&2; exit 1");
        let v = call(&bad, "arm_alarm", &json!({"id": "k7q"}))
            .await
            .unwrap();
        assert_eq!(text_of(&v), "k7q: no such alarm");
        assert_eq!(v.get("isError"), Some(&json!(true)));
        let e = check(&bad).await.unwrap_err();
        assert!(e.to_string().contains("no such alarm"), "{e}");
        assert!(check(&ok).await.is_ok());
    }

    #[tokio::test]
    async fn reads_and_moves_the_group_through_the_command() {
        // A warning on its error output is no part of the group's name.
        let (dir, cmd) = stand_in(
            "echo 'using UTC' >&2; \
             if [ \"$1\" = group ] && [ $# = 1 ]; then echo 'Home Alarms'; \
             else echo \"$@\" > \"$0.args\"; fi",
        );
        assert_eq!(group(&cmd).await.unwrap(), "Home Alarms");
        let moved = move_group(&cmd, "  Upstairs -- x ").await.unwrap();
        assert_eq!(moved, "Upstairs -- x");
        let args = std::fs::read_to_string(dir.0.join(format!("{COMMAND}.args"))).unwrap();
        assert_eq!(args.trim(), "group -- Upstairs -- x");
        // Up to 32 characters, counted as characters, not bytes.
        let longest = "é".repeat(GROUP_MAX);
        assert_eq!(move_group(&cmd, &longest).await.unwrap(), longest);
        for bad in [
            "",
            "   ",
            &"x".repeat(GROUP_MAX + 1),
            &"é".repeat(GROUP_MAX + 1),
        ] {
            assert!(move_group(&cmd, bad).await.is_err(), "{bad:?}");
        }
        // One that prints nothing on its output gave no group.
        let (_quiet, quiet) = stand_in("echo 'Home Alarms' >&2");
        assert!(group(&quiet).await.is_err());
        let (_dir, refused) =
            stand_in("echo 'still in Home Alarms: only a client on its own machine' >&2; exit 1");
        let e = move_group(&refused, "Upstairs").await.unwrap_err();
        assert!(
            e.to_string().contains("only a client on its own machine"),
            "{e}"
        );
        assert!(group(&refused).await.is_err());
    }

    #[tokio::test]
    async fn a_command_that_hangs_or_floods_is_stopped() {
        let (dir, slow) = stand_in("echo $$ > \"$0.pid\"; exec sleep 30");
        let started = std::time::Instant::now();
        let e = run(&slow, &[], Duration::from_millis(300))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("took longer"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(5));
        // It was killed: gone, or dead and not yet reaped.
        let pid = std::fs::read_to_string(dir.0.join(format!("{COMMAND}.pid"))).unwrap();
        let alive = || {
            let out = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", pid.trim()])
                .output()
                .unwrap();
            let stat = String::from_utf8_lossy(&out.stdout).trim().to_string();
            !stat.is_empty() && !stat.starts_with('Z')
        };
        assert!(
            crate::testutil::until_sync(Duration::from_secs(5), || !alive()),
            "the command still runs"
        );
        for flood in ["cat /dev/zero", "cat /dev/zero >&2"] {
            let (_dir, loud) = stand_in(flood);
            let started = std::time::Instant::now();
            let e = run(&loud, &[], TIMEOUT).await.unwrap_err();
            assert!(e.to_string().contains("printed more"), "{flood}: {e}");
            assert!(started.elapsed() < Duration::from_secs(5), "{flood}");
        }
        let e = run(Path::new("/nonexistent/alarm-sync"), &[], TIMEOUT)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("could not run"), "{e}");
    }
}
