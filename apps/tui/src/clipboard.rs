//! Copying to the clipboard. The primary way is the OSC 52 terminal escape: the terminal
//! (also over SSH) puts the text on the system clipboard, with no clipboard library.
//! Terminals that do not support it ignore the sequence, so the lobby also shows the code
//! to copy by hand. With the `clipboard` feature, the app also sets the local system
//! clipboard through `arboard` as a fallback for such terminals, except over SSH, where
//! the local clipboard is the remote machine's.

use std::io::Write;

/// How a copy went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Copied {
    /// The OSC 52 escape was sent; whether the terminal acted on it is unknown.
    Terminal,
    /// The escape was sent and the system clipboard holds the text.
    System,
}

/// The app's clipboard for one session. With the `clipboard` feature it holds the system
/// clipboard once first used: on X11 the clipboard's contents are served by this process,
/// so it must stay alive while the app runs.
pub struct Clipboard {
    #[cfg(feature = "clipboard")]
    system: Option<arboard::Clipboard>,
    #[cfg(feature = "clipboard")]
    system_off: bool,
}

impl std::fmt::Debug for Clipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Clipboard").finish_non_exhaustive()
    }
}

impl Default for Clipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl Clipboard {
    /// A clipboard that uses the system clipboard as a fallback when the `clipboard`
    /// feature is on and this is not an SSH session.
    pub fn new() -> Self {
        #[cfg(feature = "clipboard")]
        {
            Clipboard {
                system: None,
                system_off: over_ssh(),
            }
        }
        #[cfg(not(feature = "clipboard"))]
        {
            Clipboard {}
        }
    }

    /// A clipboard that only sends the OSC 52 escape.
    pub fn terminal_only() -> Self {
        #[cfg(feature = "clipboard")]
        {
            Clipboard {
                system: None,
                system_off: true,
            }
        }
        #[cfg(not(feature = "clipboard"))]
        {
            Clipboard {}
        }
    }

    /// Sends the OSC 52 escape for `text` to `terminal`, then (with the feature) sets the
    /// system clipboard too.
    pub fn copy(&mut self, text: &str, terminal: &mut impl Write) -> Copied {
        let _ = terminal.write_all(osc52(text).as_bytes());
        let _ = terminal.flush();
        if self.copy_system(text) {
            Copied::System
        } else {
            Copied::Terminal
        }
    }

    #[cfg(feature = "clipboard")]
    fn copy_system(&mut self, text: &str) -> bool {
        if self.system_off {
            return false;
        }
        if self.system.is_none() {
            match arboard::Clipboard::new() {
                Ok(clipboard) => self.system = Some(clipboard),
                Err(_) => {
                    // No clipboard here (no display server, say); OSC 52 alone from now.
                    self.system_off = true;
                    return false;
                }
            }
        }
        self.system
            .as_mut()
            .is_some_and(|c| c.set_text(text.to_owned()).is_ok())
    }

    #[cfg(not(feature = "clipboard"))]
    fn copy_system(&mut self, _text: &str) -> bool {
        false
    }
}

/// Whether the app runs in an SSH session (then only OSC 52 reaches the user's clipboard).
#[cfg(feature = "clipboard")]
fn over_ssh() -> bool {
    ["SSH_CONNECTION", "SSH_TTY", "SSH_CLIENT"]
        .iter()
        .any(|v| std::env::var_os(v).is_some())
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// The escape sequence that puts `text` on the clipboard.
pub fn osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", base64(text.as_bytes()))
}

/// Standard base64 with padding.
fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc_4648() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(plain.as_bytes()), encoded);
        }
        assert_eq!(osc52("CC1-"), "\x1b]52;c;Q0MxLQ==\x07");
    }

    #[test]
    fn copying_always_sends_the_escape() {
        let mut out = Vec::new();
        let copied = Clipboard::terminal_only().copy("CC1-", &mut out);
        assert_eq!(copied, Copied::Terminal);
        assert_eq!(out, osc52("CC1-").into_bytes());
    }
}
