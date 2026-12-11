use std::fmt;

/// Namespace for building machine-readable `CODE: message` IPC error strings.
///
/// The frontend recovers the code with `getErrorCode` using the same pattern.
pub struct DeskError;

impl DeskError {
    /// Prefix a body with a machine-readable code: the single constructor
    /// for `CODE: message` strings, so the format cannot drift per call site.
    pub fn coded(code: &str, body: impl fmt::Display) -> String {
        format!("{code}: {body}")
    }
}

/// Machine-readable error codes used at control-flow boundaries.
///
/// Convention: `CODE: human message`. The UI switches on the code, never on
/// substrings of the message. Codes are `SCREAMING_SNAKE_CASE` of 4+ chars
/// so `split_code` cannot misfire on ordinary text (e.g. `C:\...` or times).
pub mod codes {
    pub const SETTINGS_CONFLICT: &str = "SETTINGS_CONFLICT";
    pub const GAME_STATE_CONFLICT: &str = "GAME_STATE_CONFLICT";
    pub const HUBCAP_KEY_REQUIRED_FOR_UPDATES: &str = "HUBCAP_KEY_REQUIRED_FOR_UPDATES";
    pub const CONFIG_CONFLICT: &str = "CONFIG_CONFLICT";
    pub const GAME_BUSY: &str = "GAME_BUSY";

    /// Split `CODE: body` into its parts. Returns `(None, message)` when no
    /// valid code prefix is present.
    #[cfg(test)]
    pub fn split_code(message: &str) -> (Option<&str>, &str) {
        let Some(colon) = message.find(':') else {
            return (None, message);
        };
        let (code, rest) = message.split_at(colon);
        let valid = code.len() >= 4
            && code
                .chars()
                .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit());
        if valid && !rest.is_empty() {
            (Some(code), rest[1..].trim_start())
        } else {
            (None, message)
        }
    }
}
