use super::*;
use std::{fs, os::unix::fs::symlink};
use substate_client::output::hints::STATUS;

/// A checkout, and where it keeps its guidance on a status.
fn checkout() -> (tempfile::TempDir, std::path::PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let path = files::config_dir(root.path(), true)
        .unwrap()
        .join("status.yaml");
    (root, path)
}

/// What a checkout with this guidance says of a status.
fn guided(instructions: &str) -> Option<String> {
    let (root, path) = checkout();
    let yaml = format!("event: status\ninstructions: {instructions}");
    fs::write(path, yaml).unwrap();
    let values = &[("key", "{{status}}\n"), ("status", "ready")];
    event_text(root.path(), STATUS, values)
}

#[test]
fn event_guidance_is_filled_in_once() {
    let text = guided("Inspect {{key}} after {{status}}.").unwrap();
    assert_eq!(text, "Inspect {{status}}� after ready.");
}

#[test]
fn guidance_with_another_field_is_left_out() {
    assert_eq!(guided("Inspect {{secret}}"), None);
}

#[test]
fn a_checkout_without_guidance_has_none() {
    let (root, _) = checkout();
    let values = &[("key", "a"), ("status", "ready")];
    assert_eq!(event_text(root.path(), STATUS, values), None);
}

#[test]
fn guidance_is_never_read_through_a_link() {
    let (root, path) = checkout();
    symlink("/dev/null", path).unwrap();
    assert!(files::current(root.path(), Hint(STATUS)).is_err());
}

#[test]
fn only_an_event_has_guidance() {
    assert!(Hint::parse("role/fixer").is_err());
}

const ORIGINAL: &str = "event: status\ninstructions: | # guidance\n  Inspect\n# keep\n";

#[test]
fn a_revision_changes_only_the_instructions() {
    let yaml = files::revised(Hint(STATUS), ORIGINAL, "Check {{key}}").unwrap();
    assert_eq!(yaml, ORIGINAL.replace("Inspect", "Check {{key}}"));
}

#[test]
fn a_save_replaces_only_the_draft_it_was_made_from() {
    let (root, hint) = (tempfile::tempdir().unwrap(), Hint(STATUS));
    let yaml = ORIGINAL.replace("Inspect", "Check");
    files::save(root.path(), hint, None, ORIGINAL).unwrap();
    files::save(root.path(), hint, Some(ORIGINAL), &yaml).unwrap();
    let stale = [Some(ORIGINAL), None].map(|from| files::save(root.path(), hint, from, ORIGINAL));
    assert!(stale.iter().all(Result::is_err));
    assert_eq!(files::current(root.path(), hint).unwrap(), Some(yaml));
}

#[test]
fn invalid_event_edits_are_rejected() {
    let hint = Hint(STATUS);
    let yaml = hint.default_yaml();
    for invalid in [
        "",
        "{{commit}}",
        "Check {{branch}}",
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
