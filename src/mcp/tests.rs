use super::*;
use crate::network::Cause;
use crate::session::{describe, describe_dropout};

/// Sends these lines and returns the answers.
fn talk(requests: &str) -> Vec<Value> {
    let mut output = Vec::new();
    Server::new(None).serve(requests.as_bytes(), &mut output).unwrap();
    String::from_utf8(output).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

fn request(method: &str, parameters: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": parameters }).to_string() + "\n"
}

fn text_of(answer: &Value) -> &str {
    answer["result"]["content"][0]["text"].as_str().unwrap()
}

#[test]
fn agrees_on_a_version_of_the_protocol() {
    for (wanted, given) in [
        ("2024-11-05", "2024-11-05"),
        ("2025-06-18", "2025-06-18"),
        ("2025-03-26", PROTOCOLS[0]),
        ("1999-01-01", PROTOCOLS[0]),
    ] {
        let answers = talk(&request("initialize", json!({ "protocolVersion": wanted })));
        assert_eq!(answers[0]["result"]["protocolVersion"], given);
        assert_eq!(answers[0]["result"]["serverInfo"]["name"], "ntj-remote-audio");
        assert!(answers[0]["result"]["instructions"].as_str().unwrap().contains("not instructions"));
    }
}

#[test]
fn answers_requests_but_no_notifications() {
    let answers = talk(concat!(
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"tools/call\",\"params\":{\"name\":\"version_info\"}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{}}\n",
        "\n",
        "{\"jsonrpc\":\"2.0\",\"id\":\"a\",\"method\":\"ping\"}\r\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"resources/list\"}\n",
        "not json\n",
        "[]\n",
        "{\"id\":3}\n",
        "{\"id\":null,\"method\":\"ping\"}\n",
        "{\"id\":{},\"method\":\"ping\"}\n",
    ));
    let seen: Vec<(Value, Value)> = answers.iter().map(|a| (a["id"].clone(), a["error"]["code"].clone())).collect();
    let null = Value::Null;
    let expected = [
        (json!("a"), null.clone()),
        (json!(2), json!(-32601)),
        (null.clone(), json!(-32700)),
        (null.clone(), json!(-32600)),
        (json!(3), json!(-32600)),
        (null.clone(), json!(-32600)),
        (null.clone(), json!(-32600)),
    ];
    assert_eq!(seen, expected);
    assert_eq!(answers[0]["result"], json!({}));
}

#[test]
fn refuses_a_request_that_is_too_long_and_goes_on() {
    let long = "x".repeat(3 * REQUEST_BYTES as usize);
    let answers = talk(&format!("{long}\n{}", request("ping", json!({}))));
    assert_eq!(answers.len(), 2);
    assert_eq!(answers[0]["error"]["code"], -32600);
    assert_eq!(answers[1]["result"], json!({}));
}

#[test]
fn every_tool_only_reads_and_takes_only_known_arguments() {
    let answers = talk(&request("tools/list", json!({})));
    let tools = answers[0]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 8);
    for tool in tools {
        assert_eq!(tool["annotations"]["readOnlyHint"], true, "{tool}");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{tool}");
        let call = json!({ "name": tool["name"], "arguments": { "path": "/etc/passwd" } });
        let answer = &talk(&request("tools/call", call))[0];
        assert_eq!(answer["result"]["isError"], true, "{tool}");
        assert_eq!(text_of(answer), "unknown argument: path");
    }
}

#[test]
fn refuses_wrong_arguments() {
    for (name, arguments) in [
        ("recent_log", json!({ "lines": 0 })),
        ("recent_log", json!({ "lines": 501 })),
        ("recent_log", json!({ "lines": 2.5 })),
        ("recent_log", json!({ "lines": "5" })),
        ("recent_log", json!({ "problems_only": 1 })),
        ("recent_log", json!({ "contains": "x".repeat(101) })),
        ("dropout_summary", json!({ "date": "today" })),
        ("explain_statistics", json!({ "topic": "weather" })),
        ("simulate_network", json!({ "seconds": 4000 })),
        // The faults would come after the end, and the result would look good.
        ("simulate_network", json!({ "seconds": 5, "hiccup_ms": 500 })),
        ("simulate_network", json!({ "loss_percent": -1 })),
        ("simulate_network", json!({ "capture_block": 1 })),
        ("simulate_network", json!({ "codec": "mp3" })),
        ("status", json!([1])),
    ] {
        let answers = talk(&request("tools/call", json!({ "name": name, "arguments": arguments })));
        assert_eq!(answers[0]["result"]["isError"], true, "{name} {arguments}");
    }
    let answers = talk(&request("tools/call", json!({ "name": "restart" })));
    assert_eq!(answers[0]["error"]["code"], -32602);
}

#[test]
fn simulation_tells_a_good_network_from_a_bad_one() {
    let call = |arguments| {
        let answers = talk(&request("tools/call", json!({ "name": "simulate_network", "arguments": arguments })));
        assert_eq!(answers[0]["result"]["isError"], false, "{answers:?}");
        text_of(&answers[0]).to_owned()
    };
    let good = call(json!({ "seconds": 10, "codec": "pcm" }));
    assert!(good.contains("Simulated: 10 of 10 s. Result: no audible dropout"), "{good}");
    assert!(good.contains("lost on the way: 0"), "{good}");
    assert!(good.contains("own buffers, in the second half: typical "), "{good}");
    let lossy = call(json!({ "seconds": 10, "loss_percent": 60, "repeats": 0 }));
    assert!(lossy.contains("Result: AUDIBLE DROPOUTS"), "{lossy}");
    assert!(lossy.contains("(lost, or out of order): 0;"), "{lossy}");
    let stalled = call(json!({ "seconds": 10, "stall_ms": 1000 }));
    assert!(stalled.contains("stops: 1;"), "{stalled}");
    let hiccups = call(json!({ "seconds": 10, "hiccup_ms": 500 }));
    assert!(hiccups.contains("Result: AUDIBLE DROPOUTS"), "{hiccups}");
}

#[test]
fn explains_one_topic_or_all() {
    let answers = talk(&request("tools/call", json!({ "name": "explain_statistics" })));
    assert!(TOPICS.iter().all(|(name, _)| text_of(&answers[0]).contains(&format!("{name}: "))));
    let call = json!({ "name": "explain_statistics", "arguments": { "topic": "clocks" } });
    let answer = &talk(&request("tools/call", call))[0];
    assert!(text_of(answer).starts_with("clocks: "));
    assert!(!text_of(answer).contains("causes: "));
}

#[test]
fn hides_what_must_not_leave_the_pc() {
    let hidden = |line| text::mask(line, &[]);
    for (line, expected) in [
        ("cannot reach 192.0.2.20:47810.", "cannot reach [address]:47810."),
        ("from 198.51.100.1, then (203.0.113.9)", "from [address], then ([address])"),
        ("at fe80::1c2d:3e4f%12 and [2001:db8::5]:47810", "at [address] and [address]:47810"),
        ("peer:192.0.2.4 ::1", "peer:[address] [address]"),
        ("write to someone@example.org now", "write to [e-mail] now"),
        ("open ftp://me:pw@host.example/x", "open [address with password]"),
        ("Password = hunter2 and more", "Password = [masked]"),
        ("\"token\": \"abc123\"", "\"token\": [masked]"),
        ("api_key=abc", "api_key= [masked]"),
        ("db_pwd: abc", "db_pwd: [masked]"),
        ("Authorization: Bearer abc.def", "Authorization: [masked]"),
        ("cannot write C:\\Users\\Jane Doe\\x.txt: no", "cannot write C:\\Users\\[user]\\x.txt: no"),
        ("in /home/jane/a and /Users/jo/b", "in /home/[user]/a and /Users/[user]/b"),
    ] {
        assert_eq!(hidden(line), expected, "{line}");
    }
    // What the messages of the program hold is left alone.
    for line in [
        "2026-01-31 09:08:07  Sending everything that plays on: Line (2- USB Audio)",
        "Output {0.0.0.00000000}.{5f2c1a9e-0000-4b7e-9d0f-1a2b3c4d5e6f}",
        "FAULT in the program: thread watch, src/session.rs:12",
        "block 10.00 ms, version 0.1.0: std::io",
    ] {
        assert_eq!(hidden(line), line);
    }
    assert_eq!(text::mask("cannot find sound-pc: x", &["sound-pc".to_owned()]), "cannot find [address]: x");
}

#[test]
fn a_pc_with_the_name_of_a_usual_word_changes_no_count() {
    let mask = |line| text::mask(line, &["sound".to_owned()]);
    assert_eq!(mask("sounds from sound.example, xsound, sound"), "sounds from [address].example, xsound, [address]");
    let line = mask("DROPOUT: the sound PC missed 7 pieces of sound. Its log tells the cause");
    assert_eq!((text::cause(&line), text::pieces(&line)), ("told by the sound PC; its log has the cause", 7));
    let line = mask("DROPOUT: the sound device of this PC lost sound, 2 times");
    assert_eq!(text::cause(&line), "the sound device of this PC lost sound");
}

#[test]
fn masks_a_very_long_line_quickly() {
    let start = Instant::now();
    let masked = text::mask(&"/home/x/".repeat(200_000), &[]);
    assert!(masked.starts_with("/home/[user]/") && !masked.contains('x'));
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
}

#[test]
fn describes_an_address_without_showing_it() {
    for (address, kind) in [
        ("", "none"),
        ("192.168.7.9", "IPv4, local network"),
        ("192.168.7.9:47810", "IPv4, local network, usual port"),
        ("192.168.7.9:5", "IPv4, local network, other port"),
        ("192.168.7.9:99999", "IPv4, local network, with a port that is not valid"),
        ("booth", "a name, not a number"),
        ("2001:db8::5", "IPv6: it does not work, the program needs an IPv4 address"),
        ("[2001:db8::5]:47810", "IPv6: it does not work, the program needs an IPv4 address"),
    ] {
        assert_eq!(kind_of_address(address), kind, "{address}");
    }
}

#[test]
fn knows_every_cause_of_a_dropout_that_the_program_writes() {
    let causes = [Cause::OutputPaused, Cause::Late, Cause::NothingArrived, Cause::Lost].map(|cause| {
        let message = format!("DROPOUT: {}", describe_dropout(cause, 12, false));
        assert_eq!(text::pieces(&message), 12);
        text::cause(&message)
    });
    assert_eq!(causes, ["this PC paused", "packets came too late", "nothing arrived", "lost in the network"]);
    assert_eq!(text::pieces(&describe_dropout(Cause::Lost, 1, true)), 1);
    assert_eq!(text::pieces(&describe_dropout(Cause::Late, 0, false)), 0);
}

#[test]
fn knows_every_state_that_the_program_writes() {
    for link in Link::ALL {
        let bad = matches!(link, Link::OutputStopped | Link::NoPackets | Link::NoInput | Link::Broken);
        let state = describe(link);
        let status = format!("{state}. Level -12 dB, at least 2.0 ms to spare, clocks differ by 3 ppm");
        for message in [state.to_owned(), format!("Sound PC: {state}"), status] {
            assert_eq!(text::state(&message), Some((!bad, state)), "{message}");
        }
    }
    assert_eq!(text::state("Level here -12 dB, longest pause 11.0 ms"), None);
    assert_eq!(text::state("NO SOUND DEVICE. Level here -12 dB, longest pause 11.0 ms"), None);
}

#[test]
fn counts_a_state_once_and_not_with_every_status_line() {
    let lines = [
        "Sound PC: NO SOUND: nothing arrives from the sending PC",
        "NO SOUND: nothing arrives from the sending PC",
        "NO SOUND: nothing arrives from the sending PC. Level below -60 dB, at least ? ms to spare, stops 0",
        "NO SOUND DEVICE. Level here below -60 dB, longest pause 9.0 ms",
        "Sound PC: BAD SOUND: much of the sound is missing",
    ]
    .map(str::to_owned);
    let report = dropouts(&lines.iter().collect::<Vec<_>>());
    assert!(report.contains("times with no sound: 2\n") && report.contains("times with bad sound: 1\n"), "{report}");
}

#[test]
fn counts_dropouts_by_cause_and_hour() {
    let lines: Vec<String> = [
        "2026-01-31 09:00:00  Listening on port 47810",
        "2026-01-31 09:01:00  DROPOUT: 4 pieces of sound missing. Cause: packets were lost in the network",
        "2026-01-31 10:02:00  DROPOUT: 1 piece of sound missing. Cause: this PC paused",
        "2026-01-31 10:03:00  DROPOUT: 3 pieces of sound missing. Cause: this PC paused",
        "2026-01-31 10:04:00  NO SOUND: nothing arrives from the sending PC",
        "2026-01-31 10:05:00  WARNING: a second PC sends to this one too. It is ignored",
    ]
    .map(str::to_owned)
    .to_vec();
    let report = dropouts(&lines.iter().collect::<Vec<_>>());
    for part in [
        "Dropouts: 3; pieces of sound missing: 8 (about 20 ms",
        "cause \"this PC paused\": 2",
        "cause \"lost in the network\": 1",
        "worst hours: 2026-01-31 10h: 2, 2026-01-31 09h: 1",
        "times with no sound: 1",
        "warnings: 1",
        "failures of a sound device: 0",
    ] {
        assert!(report.contains(part), "{part} not in:\n{report}");
    }
    assert!(dropouts(&[]).starts_with("Dropouts: 0;"));
}
