//! Behaviour of `InstanceKey`: what an explicit key may be.

use lightshuttle_spec::{InstanceKey, InstanceKeyError, MAX_INSTANCE_KEY_LENGTH};

#[test]
fn parse_accepts_a_dns_label() {
    let key = InstanceKey::parse("feat-x-a1b2c3").expect("valid key");
    assert_eq!(key.as_str(), "feat-x-a1b2c3");
    assert_eq!(key.to_string(), "feat-x-a1b2c3");
}

#[test]
fn parse_accepts_a_single_character_and_the_maximum_length() {
    assert!(InstanceKey::parse("a").is_ok());
    assert!(InstanceKey::parse(&"a".repeat(MAX_INSTANCE_KEY_LENGTH)).is_ok());
}

#[test]
fn parse_refuses_empty() {
    assert_eq!(InstanceKey::parse(""), Err(InstanceKeyError::Empty));
}

#[test]
fn parse_refuses_33_characters() {
    let value = "a".repeat(33);
    assert_eq!(
        InstanceKey::parse(&value),
        Err(InstanceKeyError::TooLong { key: value })
    );
}

#[test]
fn parse_refuses_uppercase_dot_underscore_and_edge_dashes() {
    for value in ["Feat", "a.b", "a_b", "-a", "a-"] {
        assert_eq!(
            InstanceKey::parse(value),
            Err(InstanceKeyError::InvalidCharacters {
                key: value.to_string()
            }),
            "{value} should be refused"
        );
    }
}

#[test]
fn errors_cite_the_pattern_and_the_maximum_length() {
    let message = InstanceKey::parse("A").expect_err("invalid").to_string();
    assert!(
        message.contains("^[a-z0-9]([a-z0-9-]{0,30}[a-z0-9])?$"),
        "{message}"
    );
    let message = InstanceKey::parse(&"a".repeat(40))
        .expect_err("too long")
        .to_string();
    assert!(message.contains("32"), "{message}");
}
