//! Reads the file of messages, and hides what must not leave this PC.

use chrono::NaiveDateTime;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::SystemTime;

/// Only so much of the end of a file of messages is read.
const TAIL_BYTES: u64 = 4 << 20;
/// Longest line that is kept.
const LINE_CHARS: usize = 500;
const SECRETS: [&str; 8] = ["password", "passwd", "secret", "token", "apikey", "api_key", "api-key", "authorization"];

/// Hides network addresses, e-mail addresses, passwords and keys, and the names of users in paths. `private` are more
/// texts to hide, for example the saved name of the other PC.
pub fn mask(line: &str, private: &[String]) -> String {
    let mut line = line.to_owned();
    for text in private {
        line = line.replace(text, "[address]");
    }
    hide_addresses(&hide_words_with_at(&hide_users(&hide_secrets(&line))))
}

/// Everything after `password=`, `token:` and the like.
fn hide_secrets(line: &str) -> String {
    // Keeps the length, so that places in one are places in the other.
    let lower = line.to_ascii_lowercase();
    let after_name = |name: &str| {
        lower.match_indices(name).find_map(|(at, _)| {
            let rest = lower[at + name.len()..].trim_start_matches([' ', '"', '\'']);
            rest.starts_with([':', '=']).then(|| line.len() - rest.len() + 1)
        })
    };
    let bearer = lower.find("bearer ").map(|at| at + "bearer".len());
    match SECRETS.iter().filter_map(|name| after_name(name)).chain(bearer).min() {
        Some(at) => format!("{} [masked]", &line[..at]),
        None => line.to_owned(),
    }
}

/// The name of the user in `C:\Users\name\...` and `/home/name/...`.
fn hide_users(line: &str) -> String {
    let mut line = line.to_owned();
    for marker in ["\\users\\", "/users/", "/home/"] {
        let mut from = 0;
        while let Some(found) = line.to_ascii_lowercase()[from..].find(marker) {
            let start = from + found + marker.len();
            let length = line[start..].find(['/', '\\']).unwrap_or(line.len() - start);
            line.replace_range(start..start + length, "[user]");
            from = start + "[user]".len();
        }
    }
    line
}

/// E-mail addresses, and addresses with a user name and password.
fn hide_words_with_at(line: &str) -> String {
    let hidden = |word: &str| {
        let Some((name, host)) = word.split_once('@') else { return word.to_owned() };
        if name.is_empty() || host.is_empty() {
            word.to_owned()
        } else if word.contains("://") {
            "[address with password]".to_owned()
        } else {
            "[e-mail]".to_owned()
        }
    };
    line.split(' ').map(hidden).collect::<Vec<_>>().join(" ")
}

/// IPv4 and IPv6 addresses. A port stays.
fn hide_addresses(line: &str) -> String {
    let part_of_address = |c: char| c.is_ascii_alphanumeric() || ".:%[]".contains(c);
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while !rest.is_empty() {
        let start = rest.find(part_of_address).unwrap_or(rest.len());
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let end = rest.find(|c| !part_of_address(c)).unwrap_or(rest.len());
        out.push_str(&hide_address(&rest[..end]));
        rest = &rest[end..];
    }
    out
}

/// One word without spaces that may be an address, with punctuation around it.
fn hide_address(word: &str) -> String {
    // As it is first: an IPv6 address may end with colons.
    for core in [word.trim_end_matches('.'), word.trim_matches(['.', ':']), word.trim_matches(['.', ':', '[', ']'])] {
        let hidden = if let Ok(address) = core.parse::<SocketAddr>() {
            format!("[address]:{}", address.port())
        } else if core.split('%').next().is_some_and(|core| core.parse::<IpAddr>().is_ok()) {
            "[address]".to_owned()
        } else {
            continue;
        };
        return word.replacen(core, &hidden, 1);
    }
    // For example after a name and a colon.
    let part = |part: &str| {
        let core = part.trim_matches(['.', '[', ']']);
        if core.parse::<Ipv4Addr>().is_ok() { part.replacen(core, "[address]", 1) } else { part.to_owned() }
    };
    word.split(':').map(part).collect::<Vec<_>>().join(":")
}

/// The end of a file of messages, already masked.
pub struct Messages {
    pub lines: Vec<String>,
    pub bytes: u64,
    pub changed: Option<SystemTime>,
}

impl Messages {
    pub fn read(path: &Path, private: &[String]) -> std::io::Result<Self> {
        let mut file = File::open(path)?;
        let about = file.metadata()?;
        let skipped = about.len().saturating_sub(TAIL_BYTES);
        file.seek(SeekFrom::Start(skipped))?;
        let mut bytes = Vec::new();
        file.take(TAIL_BYTES).read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes);
        // The first line of a part of the file is only a part of a line.
        let lines = text.lines().skip(usize::from(skipped > 0));
        let short = |line: &str| mask(line, private).chars().take(LINE_CHARS).collect();
        Ok(Self { lines: lines.map(short).collect(), bytes: about.len(), changed: about.modified().ok() })
    }
}

/// Time and message of a line.
pub fn parse(line: &str) -> Option<(NaiveDateTime, &str)> {
    let time = NaiveDateTime::parse_from_str(line.get(..19)?, "%Y-%m-%d %H:%M:%S").ok()?;
    Some((time, line.get(19..)?.trim_start()))
}

/// The message of a line; a line without a time is a message as a whole.
pub fn message(line: &str) -> &str {
    parse(line).map_or(line, |(_, message)| message)
}

/// Something went wrong.
pub fn is_problem(line: &str) -> bool {
    const PROBLEMS: [&str; 10] = [
        "NO SOUND",
        "BAD SOUND",
        "DROPOUT",
        "SOUND DEVICE FAILED",
        "STOPPED",
        "FAULT",
        "WARNING",
        "Error",
        "The window does not work",
        "The check stopped",
    ];
    let message = message(line).trim_start_matches("Sound PC: ");
    PROBLEMS.iter().any(|start| message.starts_with(start)) || message.contains("does not work:")
}

/// Why sound was missing, from the text of a dropout.
pub fn cause(message: &str) -> &'static str {
    const CAUSES: [(&str, &str); 6] = [
        ("this PC paused", "this PC paused"),
        ("packets came too late", "packets came too late"),
        ("nothing arrived;", "nothing arrived"),
        ("packets were lost in the network", "lost in the network"),
        ("the sound PC missed", "told by the sound PC; its log has the cause"),
        ("the sound device of this PC lost sound", "the sound device of this PC lost sound"),
    ];
    CAUSES.iter().find(|(part, _)| message.contains(part)).map_or("other", |(_, name)| name)
}

/// Pieces of sound that a dropout names.
pub fn pieces(message: &str) -> u64 {
    let Some(at) = message.find(" piece") else { return 0 };
    message[..at].rsplit(' ').next().and_then(|number| number.parse().ok()).unwrap_or(0)
}

/// What a session does, if this message starts one.
pub fn session_start(message: &str) -> Option<&'static str> {
    const STARTS: [(&str, &str); 4] = [
        ("Listening on port ", "play (sound PC)"),
        ("Sending everything that plays on: ", "send the sound of this PC"),
        ("Sending a test tone", "send a test tone"),
        ("Sound check, version ", "check of the sound devices"),
    ];
    STARTS.iter().find(|(start, _)| message.starts_with(start)).map(|(_, what)| *what)
}
