//! The MCP server as a program of its own, over its standard input and output.

use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const PROGRAM: &str = env!("CARGO_BIN_EXE_ntj-remote-audio");

/// An empty folder that is removed at the end.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("remote-audio-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The program with a home of its own, so that it sees no settings of this PC.
fn program(home: &Path) -> Command {
    let mut command = Command::new(PROGRAM);
    for variable in ["APPDATA", "HOME", "XDG_CONFIG_HOME", "TMPDIR", "TMP", "TEMP"] {
        command.env(variable, home);
    }
    command
}

/// Calls the tools one after the other. Returns for each the text and whether it failed.
fn call(home: &Path, log: &Path, calls: &[(&str, Value)]) -> Vec<(String, bool)> {
    let mut server = program(home)
        .args(["mcp", "--log"])
        .arg(log)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut requests = vec![
        json!({ "jsonrpc": "2.0", "id": "start", "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": "list", "method": "tools/list" }),
    ];
    for (id, (name, arguments)) in calls.iter().enumerate() {
        let parameters = json!({ "name": name, "arguments": arguments });
        requests.push(json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": parameters }));
    }
    let mut input = server.stdin.take().unwrap();
    for request in requests {
        writeln!(input, "{request}").unwrap();
    }
    drop(input);
    let done = server.wait_with_output().unwrap();
    assert!(done.status.success());
    assert_eq!(String::from_utf8_lossy(&done.stderr), "");
    // Every line must be a message of the protocol.
    let mut answers: Vec<Value> =
        String::from_utf8(done.stdout).unwrap().lines().map(|line| serde_json::from_str(line).expect(line)).collect();
    assert_eq!(answers.len(), calls.len() + 2);
    assert!(answers.iter().all(|answer| answer["jsonrpc"] == "2.0"));
    assert_eq!(answers.remove(0)["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(answers.remove(0)["result"]["tools"].as_array().unwrap().len(), 8);
    answers
        .iter()
        .map(|answer| {
            let result = &answer["result"];
            (result["content"][0]["text"].as_str().unwrap().to_owned(), result["isError"].as_bool().unwrap())
        })
        .collect()
}

fn all_tools() -> Vec<(&'static str, Value)> {
    vec![
        ("status", json!({})),
        ("recent_log", json!({})),
        ("dropout_summary", json!({})),
        ("last_session", json!({})),
        ("saved_settings", json!({})),
        ("explain_statistics", json!({ "topic": "states" })),
        ("simulate_network", json!({ "seconds": 10 })),
        ("version_info", json!({})),
    ]
}

/// Where the window saves its settings, below the home that [`program`] gives.
fn settings_folder(home: &Path) -> PathBuf {
    let base = if cfg!(target_os = "macos") { home.join("Library/Application Support") } else { home.to_owned() };
    base.join("ntj-remote-audio")
}

#[test]
fn says_clearly_that_nothing_ran() {
    let home = Folder::new("empty");
    let answers = call(&home.0, &home.0.join("missing.txt"), &all_tools());
    let [status, recent, summary, last, settings, explained, simulated, version] = &answers[..] else { panic!() };
    assert!(!status.1 && status.0.contains("Running: no sign of it"), "{status:?}");
    assert!(status.0.contains("Saved settings: none"), "{status:?}");
    for missing in [recent, summary, last] {
        assert!(missing.1 && missing.0.starts_with("No file of messages found"), "{missing:?}");
    }
    assert!(!settings.1 && settings.0.starts_with("No saved settings"), "{settings:?}");
    assert!(explained.0.starts_with("states: "));
    assert!(simulated.0.contains("no audible dropout"), "{simulated:?}");
    assert!(version.0.contains(env!("CARGO_PKG_VERSION")));
    // It only reads: no settings, no lock of the window, no file of messages.
    assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 0);
}

#[test]
fn reads_the_messages_and_settings_without_changing_them() {
    let home = Folder::new("full");
    let settings = settings_folder(&home.0);
    std::fs::create_dir_all(&settings).unwrap();
    let saved = "sends=true\noutput_name=Speakers\noutput_id=abc\naddress=booth-computer:47810\nrunning=true\n";
    std::fs::write(settings.join("settings.txt"), saved).unwrap();
    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    let messages = format!(
        "2026-01-31 08:00:00  Listening on port 47810\n\
         2026-01-31 08:00:09  STOPPED: an old fault\n\
         2026-01-31 09:00:00  Sending everything that plays on: Speakers\n\
         2026-01-31 09:00:05  Error: cannot reach booth-computer at 198.51.100.9 password=swordfish\n\
         2026-01-31 09:00:30  SOUND DEVICE FAILED, trying again: gone\n\
         2026-01-31 09:01:00  DROPOUT: the sound PC missed 7 pieces of sound. Its log tells the cause\n\
         {now}  Level here -12 dB, longest pause 11.0 ms, sound lost by the device 0 times, 0 packets could not be sent\n"
    );
    let log = home.0.join("messages.txt");
    std::fs::write(&log, &messages).unwrap();

    let mut calls = all_tools();
    calls.push(("recent_log", json!({ "lines": 2 })));
    calls.push(("recent_log", json!({ "problems_only": true, "contains": "DEVICE" })));
    // A filter must not tell what is hidden.
    calls.push(("recent_log", json!({ "contains": "swordfish" })));
    calls.push(("dropout_summary", json!({ "date": "2026-01-30" })));
    calls.push(("dropout_summary", json!({ "date": "2026-1-31" })));
    let answers = call(&home.0, &log, &calls);

    for (text, failed) in &answers {
        assert!(!failed, "{text}");
        for secret in ["booth-computer", "198.51.100.9", "swordfish"] {
            assert!(!text.contains(secret), "{secret} in: {text}");
        }
    }
    let text = |at: usize| answers[at].0.as_str();
    assert!(text(0).contains("Running: probably"), "{}", text(0));
    assert!(text(0).contains("Saved settings: send (the ProPresenter PC); starts by itself: yes"));
    assert!(text(0).contains("Problem: the sound device failed"), "{}", text(0));
    assert!(!text(0).contains("Problem: the last session stopped"), "that was an older session");
    assert!(text(1).starts_with("7 lines, the file named with --log"), "{}", text(1));
    assert!(text(1).contains("cannot reach [address] at [address] password= [masked]"), "{}", text(1));
    assert!(text(2).contains("Dropouts: 1; pieces of sound missing: 7"), "{}", text(2));
    assert!(text(3).contains("Last session: send the sound of this PC"), "{}", text(3));
    assert!(text(3).contains("probably still going") && !text(3).contains("an old fault"), "{}", text(3));
    assert!(text(3).contains("Last status line: ") && text(3).contains("Level here -12 dB"));
    assert!(text(4).contains("Address of the sound PC: a name, not a number, usual port"), "{}", text(4));
    assert!(text(4).contains("Sound output: Speakers"));
    assert!(text(8).starts_with("2 lines"), "{}", text(8));
    assert!(text(8).contains("Level here") && !text(8).contains("Listening"));
    assert!(text(9).starts_with("1 lines") && text(9).contains("SOUND DEVICE FAILED"), "{}", text(9));
    assert!(text(10).starts_with("0 lines"), "{}", text(10));
    assert!(text(11).contains("Dropouts: 0;"), "{}", text(11));
    assert!(text(12).contains("Dropouts: 1;"), "{}", text(12));

    assert_eq!(std::fs::read_to_string(&log).unwrap(), messages);
    assert_eq!(std::fs::read_to_string(settings.join("settings.txt")).unwrap(), saved);
    assert_eq!(std::fs::read_dir(&settings).unwrap().count(), 1, "no lock of the window");
}

#[test]
fn reads_what_the_program_itself_writes() {
    let home = Folder::new("real");
    let log = home.0.join("messages.txt");
    let ran = program(&home.0)
        .args(["receive", "--simulate", "--port", "0", "--seconds", "1", "--log"])
        .arg(&log)
        .output()
        .unwrap();
    assert!(ran.status.success(), "{ran:?}");
    let answers = call(&home.0, &log, &[("last_session", json!({}))]);
    let (text, failed) = &answers[0];
    assert!(!failed && text.contains("Last session: play (sound PC)"), "{text}");
    assert!(text.contains("A test without a sound device: nothing was played"), "{text}");
}

#[test]
fn status_tells_how_the_session_is_now() {
    let home = Folder::new("stopped");
    let log = home.0.join("messages.txt");
    let calls = [("status", json!({})), ("last_session", json!({}))];
    let now = chrono::Local::now().naive_local();
    let write = |time: chrono::NaiveDateTime, message: &str| {
        let time = time.format("%Y-%m-%d %H:%M:%S");
        std::fs::write(&log, format!("{time}  Listening on port 47810\n{time}  {message}\n")).unwrap();
        call(&home.0, &log, &calls)
    };
    let answers = write(now, "NO SOUND: nothing arrives from the sending PC");
    assert!(answers[0].0.contains("Problem: the last state of the sound was NO SOUND: nothing"), "{}", answers[0].0);
    let answers = write(now, "Sound PC: Sound arrives");
    assert!(answers[0].0.contains("Consistency checks: nothing found"), "{}", answers[0].0);
    let answers = write(now, "NO SOUND DEVICE. Level here below -60 dB, longest pause 9.0 ms");
    assert!(answers[0].0.contains("has no sound device to send from"), "{}", answers[0].0);
    let answers = write(now, "STOPPED: cannot listen");
    assert!(answers[0].0.contains("Running: no session. The last one stopped"), "{}", answers[0].0);
    assert!(!answers[1].0.contains("still going"), "{}", answers[1].0);
    // The file of a PC in another time zone.
    let answers = write(now + chrono::Duration::hours(3), "Sound arrives");
    assert!(answers[0].0.contains("Running: unknown."), "{}", answers[0].0);
    assert!(!answers[1].0.contains("still going"), "{}", answers[1].0);
}

#[test]
fn keeps_only_the_end_of_a_very_large_file_and_of_a_long_answer() {
    let home = Folder::new("large");
    let log = home.0.join("messages.txt");
    let mut messages = "2026-01-31 08:00:00  the oldest line\n".to_owned();
    for n in 0..20_000 {
        messages += &format!("2026-01-31 09:00:00  line {n} {}\n", "y".repeat(600));
    }
    std::fs::write(&log, messages).unwrap();
    let calls = [("recent_log", json!({ "lines": 500 })), ("recent_log", json!({ "contains": "oldest" }))];
    let calls: Vec<_> = calls.into_iter().chain([("dropout_summary", json!({}))]).collect();
    let answers = call(&home.0, &log, &calls);
    assert!(answers[0].0.len() <= 64 << 10);
    assert!(answers[0].0.contains("older lines did not fit]") && answers[0].0.contains("y [line truncated]"));
    assert!(answers.iter().all(|(text, _)| text.contains("only its last 4 MB were read")), "{:?}", answers[1]);
    assert!(answers[0].0.contains("line 19999 ") && !answers[0].0.contains("line 19000 "));
    assert!(answers[1].0.starts_with("0 lines"), "{:?}", answers[1]);
}

#[test]
fn refuses_unknown_options() {
    let ran = Command::new(PROGRAM).args(["mcp", "--port", "1"]).output().unwrap();
    assert!(!ran.status.success());
    assert!(ran.stdout.is_empty());
    assert!(String::from_utf8_lossy(&ran.stderr).contains("unknown option: --port"));
}
