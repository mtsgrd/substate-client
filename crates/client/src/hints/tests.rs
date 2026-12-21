use super::*;
use std::{fs, os::unix::fs::symlink};
use substate_client::output::hints::STATUS;

#[test]
fn event_guidance_is_local_and_single_pass() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let dir = files::config_dir(a.path(), "hints", true).unwrap();
    let path = dir.join("status.yaml");
    fs::write(
        &path,
        "event: status\ninstructions: Inspect {{key}} after {{status}}.",
    )
    .unwrap();
    let values = &[("key", "{{status}}\n"), ("status", "ready")];
    assert_eq!(
        event_text(a.path(), STATUS, values).unwrap(),
        "Inspect {{status}}� after ready."
    );
    assert!(event_text(b.path(), STATUS, values).is_none());
    fs::write(&path, "event: status\ninstructions: Inspect {{secret}}").unwrap();
    assert!(event_text(a.path(), STATUS, values).is_none());
    fs::remove_file(&path).unwrap();
    symlink("/dev/null", &path).unwrap();
    assert!(files::current(a.path(), Hint::Event(STATUS)).is_err());
    assert!(Hint::parse("role/fixer").is_err());
}

#[test]
fn save_preserves_trigger_and_refuses_a_stale_draft() {
    let root = tempfile::tempdir().unwrap();
    let hint = Hint::Event(STATUS);
    let original = "event: status\ninstructions: | # guidance\n  Inspect\n# keep\n";
    files::save(root.path(), hint, None, original).unwrap();
    let yaml = files::revised(hint, original, "Check {{key}}").unwrap();
    assert_eq!(yaml, original.replace("Inspect", "Check {{key}}"));
    files::save(root.path(), hint, Some(original), &yaml).unwrap();
    assert!(files::save(root.path(), hint, Some(original), original).is_err());
    assert!(files::save(root.path(), hint, None, original).is_err());
    assert_eq!(files::current(root.path(), hint).unwrap().unwrap(), yaml);
    assert!(files::revised(hint, original, "Check {{branch}}").is_err());
}

#[test]
fn invalid_event_edits_are_rejected() {
    let hint = Hint::Event(STATUS);
    let yaml = hint.default_yaml().unwrap();
    for invalid in [
        "",
        "{{commit}}",
        "missing {{key",
        "stray }}",
        "bad\u{202e}",
        &"a".repeat(181),
    ] {
        assert!(files::revised(hint, &yaml, invalid).is_err());
    }
    assert!(
        hint.describe("event: report\ninstructions: Inspect")
            .is_err()
    );
    assert!(
        hint.describe("event: status\ninstructions: Inspect\nwhen: never")
            .is_err()
    );
}
