use crate::core::error::{codes, DeskError};

#[test]
fn test_code_registry_roundtrip() {
    // Every control-flow code parses back to itself with its body intact.
    for (produced, code) in [
        (
            DeskError::coded(codes::SETTINGS_CONFLICT, "k changed; retry"),
            codes::SETTINGS_CONFLICT,
        ),
        (
            DeskError::coded(codes::GAME_STATE_CONFLICT, "f changed; retry"),
            codes::GAME_STATE_CONFLICT,
        ),
        (
            DeskError::coded(codes::HUBCAP_KEY_REQUIRED_FOR_UPDATES, "need key"),
            codes::HUBCAP_KEY_REQUIRED_FOR_UPDATES,
        ),
        (
            DeskError::coded(codes::CONFIG_CONFLICT, "changed; retry"),
            codes::CONFIG_CONFLICT,
        ),
        (
            DeskError::coded(codes::GAME_BUSY, "retry later"),
            codes::GAME_BUSY,
        ),
    ] {
        let (parsed, body) = codes::split_code(&produced);
        assert_eq!(parsed, Some(code));
        assert!(!body.is_empty());
    }
    // Ordinary text is never mistaken for a code.
    for plain in [
        "Steam installation path is required",
        "C:\\Games\\Foo",
        "12:45:40.924 something happened",
        "ERR: too short",
        "",
    ] {
        assert_eq!(codes::split_code(plain), (None, plain));
    }
}
