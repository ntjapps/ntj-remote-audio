//! What the window remembers between two starts: a small text file with one `name=value` per line.

use crate::session::{Job, Output, Sound};
use std::fs::{File, TryLockError};
use std::path::PathBuf;

const FILE: &str = "settings.txt";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// True on the ProPresenter PC. None: not chosen yet.
    pub sends: Option<bool>,
    /// None is the standard output.
    pub output: Option<Output>,
    /// Address of the sound PC.
    pub address: String,
    /// It ran when the program was closed, so it starts again by itself.
    pub running: bool,
}

impl Settings {
    /// What this PC does with these settings. None: not chosen yet.
    pub fn job(&self, test: bool) -> Option<Job> {
        let sound = match &self.output {
            _ if test => Sound::Test,
            Some(output) => Sound::Output(output.clone()),
            None => Sound::Standard,
        };
        let address = || self.address.trim().to_owned();
        self.sends.map(|sends| if sends { Job::Send(sound, address()) } else { Job::Play(sound) })
    }

    fn read(text: &str) -> Self {
        let mut settings = Self::default();
        let (mut name, mut id) = (String::new(), String::new());
        for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
            match key {
                "sends" => settings.sends = value.parse().ok(),
                "output_name" => value.clone_into(&mut name),
                "output_id" => value.clone_into(&mut id),
                "address" => value.clone_into(&mut settings.address),
                "running" => settings.running = value == "true",
                _ => {}
            }
        }
        settings.output = (!id.is_empty()).then_some(Output { name, id });
        settings
    }

    fn write(&self) -> String {
        // A line break inside a value would start a new one.
        let clean = |text: &str| text.replace(['\r', '\n'], " ");
        let mut text = String::new();
        if let Some(sends) = self.sends {
            text += &format!("sends={sends}\n");
        }
        if let Some(output) = &self.output {
            text += &format!("output_name={}\noutput_id={}\n", clean(&output.name), clean(&output.id));
        }
        text + &format!("address={}\nrunning={}\n", clean(&self.address), self.running)
    }

    /// Where the settings are saved. None: this system names no folder for them.
    pub fn file() -> Option<PathBuf> {
        folder().map(|folder| folder.join(FILE))
    }

    /// Without a readable file these are the settings of a first start.
    pub fn load() -> Self {
        let text = folder().and_then(|folder| std::fs::read_to_string(folder.join(FILE)).ok());
        text.map_or_else(Self::default, |text| Self::read(&text))
    }

    pub fn save(&self) -> std::io::Result<()> {
        let folder = folder().ok_or(std::io::ErrorKind::NotFound)?;
        std::fs::create_dir_all(&folder)?;
        // In two steps, so that a power cut never leaves half a file.
        let new = folder.join("settings.new");
        std::fs::write(&new, self.write())?;
        std::fs::rename(new, folder.join(FILE))
    }
}

/// Keeps this program marked as open while it exists.
pub struct Claim(#[expect(dead_code, reason = "holds the lock on the file")] Option<File>);

/// Marks this program as open. None: it is open already. Other problems are ignored, as they must not prevent sound.
pub fn claim() -> Option<Claim> {
    let open = |folder: PathBuf| {
        std::fs::create_dir_all(&folder).ok()?;
        File::options().create(true).append(true).open(folder.join("open.lock")).ok()
    };
    let Some(file) = folder().and_then(open) else { return Some(Claim(None)) };
    match file.try_lock() {
        Err(TryLockError::WouldBlock) => None,
        _ => Some(Claim(Some(file))),
    }
}

/// Folder for the settings of this user.
fn folder() -> Option<PathBuf> {
    let variable = |name| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    let base = if cfg!(windows) {
        variable("APPDATA")
    } else if cfg!(target_os = "macos") {
        variable("HOME").map(|home| home.join("Library/Application Support"))
    } else {
        variable("XDG_CONFIG_HOME").or_else(|| variable("HOME").map(|home| home.join(".config")))
    };
    base.map(|base| base.join("ntj-remote-audio"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_it_wrote() {
        let output = Some(Output { name: "Line = out\nleft".into(), id: "{0.0.0}.{abc}".into() });
        let settings = Settings { sends: Some(true), output, address: "192.0.2.10".into(), running: true };
        let mut read = Settings::read(&settings.write());
        assert_eq!(read.output.as_ref().unwrap().name, "Line = out left");
        read.output = settings.output.clone();
        assert_eq!(read, settings);
        assert_eq!(Settings::read(&Settings::default().write()), Settings::default());
        assert_eq!(Settings::read("nonsense\nsends=maybe\nrunning=\n\u{0}=\n"), Settings::default());
    }
}
