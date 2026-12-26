//! What an app and whoever asks it to quit say to each other: one JSON line each way.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;

/// The longest request or reply line, without the newline.
pub const MAX_LINE_BYTES: usize = 64 * 1024;

/// A kind of work that quitting the app would interrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkKind {
    /// A call or screen sharing
    Call,
    /// Sending messages, attachments or clips
    Send,
    /// Copying, moving, uploading or downloading with a network location
    Transfer,
    /// Copying, moving, deleting, compressing or extracting files on this device
    Files,
    /// Downloading data the app uses, such as a dictionary
    Download,
    /// Edits that are not saved
    Unsaved,
    /// Showing an extended display
    Display,
}

impl WorkKind {
    pub const fn id(self) -> &'static str {
        match self {
            Self::Call => "call",
            Self::Send => "send",
            Self::Transfer => "transfer",
            Self::Files => "files",
            Self::Download => "download",
            Self::Unsaved => "unsaved",
            Self::Display => "display",
        }
    }

    /// What the user reads (in Japanese), for example in the confirmation to interrupt it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Call => "通話中",
            Self::Send => "送信中",
            Self::Transfer => "転送中",
            Self::Files => "ファイル操作中",
            Self::Download => "ダウンロード中",
            Self::Unsaved => "未保存の編集あり",
            Self::Display => "拡張画面の接続中",
        }
    }
}

/// Work in progress, as [`Status`] reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Work {
    /// A [`WorkKind::id`]. An app newer than its asker may report a kind that the asker does not know
    pub kind: String,
    /// What the user reads
    pub label: String,
}

impl From<WorkKind> for Work {
    fn from(kind: WorkKind) -> Self {
        Self {
            kind: kind.id().to_owned(),
            label: kind.label().to_owned(),
        }
    }
}

/// The state of a running app. Pinohub also reads it from apps with an older plugin: a field added later needs
/// `#[serde(default)]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub app_id: String,
    pub version: String,
    pub pid: u32,
    /// The executable the process was started from
    pub exe: PathBuf,
    /// Whether a window is shown (false: the app is only in the tray)
    pub window_visible: bool,
    /// Work in progress, at most one entry per kind
    pub work: Vec<Work>,
    /// Passed as `confirmed` to `exit` or `restart` to interrupt the work in `work`
    pub mark: String,
    /// Linux: the executable has been replaced, so a restart runs the new one
    pub replaced: bool,
    /// The app is already saving or quitting
    pub closing: bool,
}

/// The outcome of `prepare`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "result", rename_all = "camelCase")]
pub enum PrepareOutcome {
    /// Saved and interrupted: the installer may run now
    Ready,
    /// Work that was not confirmed is in progress: ask the user, then prepare again with `status.mark`
    Confirm { status: Status },
    /// The app is already quitting, restarting or preparing
    Busy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase")]
pub enum Command {
    Status,
    /// Save and quit
    Exit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confirmed: Option<String>,
    },
    /// Linux: save and restart, if the executable has been replaced
    Restart {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confirmed: Option<String>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub v: u32,
    #[serde(flatten)]
    pub command: Command,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "camelCase")]
pub enum Reply {
    Status {
        status: Status,
    },
    /// The app saves and quits
    Exiting {
        status: Status,
    },
    /// The app saves and restarts
    Restarting {
        status: Status,
    },
    /// Work that was not confirmed is in progress (or started since the confirmation): nothing was done
    Confirm {
        status: Status,
    },
    /// `restart`: the executable has not been replaced
    NotReplaced {
        status: Status,
    },
    Error {
        code: String,
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_one_flat_object() {
        let line = serde_json::to_string(&Request {
            v: PROTOCOL_VERSION,
            command: Command::Exit {
                confirmed: Some("a:1".to_owned()),
            },
        })
        .unwrap();
        assert_eq!(line, r#"{"v":1,"cmd":"exit","confirmed":"a:1"}"#);
        let request: Request = serde_json::from_str(r#"{"v":1,"cmd":"status"}"#).unwrap();
        assert_eq!(request.command, Command::Status);
    }

    /// Android's Kotlin names the kinds too, for the work of its native parts
    #[test]
    fn a_kind_is_the_same_in_kotlin() {
        let kotlin = include_str!("../android/src/main/java/dev/threepino/updaterestart/Work.kt");
        for kind in [
            WorkKind::Call,
            WorkKind::Send,
            WorkKind::Transfer,
            WorkKind::Files,
            WorkKind::Download,
            WorkKind::Unsaved,
            WorkKind::Display,
        ] {
            let entry = format!("(\"{}\", \"{}\")", kind.id(), kind.label());
            assert!(kotlin.contains(&entry), "{entry}");
        }
    }

    #[test]
    fn a_kind_has_the_id_it_is_sent_as() {
        for kind in [
            WorkKind::Call,
            WorkKind::Send,
            WorkKind::Transfer,
            WorkKind::Files,
            WorkKind::Download,
            WorkKind::Unsaved,
            WorkKind::Display,
        ] {
            assert_eq!(serde_json::to_value(kind).unwrap(), kind.id());
        }
    }
}
