//! What a task's approval is bound to: the task and what it will run, so an edit asks again.

/// A hash of the task's runner, name, the task file's text and the task's own definition. Fields
/// are length-prefixed, so one cannot be moved into the next.
///
/// An imported file that changes a task's body changes `definition` when the runner reports the
/// body (every adapter does, either in its list or through `definition_command`). It does not
/// cover code the task *calls* (`node scripts/test.js`): that is repository code like any other,
/// and the sandbox, not this digest, bounds what it can do.
#[must_use]
pub fn definition_digest(runner: &str, task: &str, source_text: &str, definition: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    for field in [runner, task, source_text, definition] {
        hasher.update(&(field.len() as u64).to_le_bytes());
        hasher.update(field.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

/// The first twelve characters: enough to tell definitions apart in a prompt or a list.
#[must_use]
pub fn short_digest(digest: &str) -> &str {
    &digest[..digest.len().min(12)]
}

/// The key an approval of this exact task is remembered under, the same string for "this chat"
/// and for "always". `network` is part of it: allowing a task offline says nothing about online.
#[must_use]
pub fn grant_key(runner: &str, task: &str, digest: &str, network: bool) -> String {
    let net = if network { "+net" } else { "" };
    format!("task_run:{runner}:{task}@{digest}{net}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_digest_changes_with_any_field_and_fields_do_not_run_together() {
        let base = definition_digest("must", "build", "file", "body");
        assert_eq!(base, definition_digest("must", "build", "file", "body"));
        for other in [
            definition_digest("just", "build", "file", "body"),
            definition_digest("must", "test", "file", "body"),
            definition_digest("must", "build", "file2", "body"),
            definition_digest("must", "build", "file", "body2"),
            definition_digest("must", "buildf", "ile", "body"),
        ] {
            assert_ne!(base, other);
        }
    }

    #[test]
    fn a_grant_key_names_the_task_the_definition_and_the_network() {
        let d = definition_digest("must", "build", "f", "b");
        let key = grant_key("must", "build", &d, false);
        assert!(key.starts_with("task_run:must:build@") && !key.ends_with("+net"));
        assert!(grant_key("must", "build", &d, true).ends_with("+net"));
        assert_ne!(
            key,
            grant_key(
                "must",
                "build",
                &definition_digest("must", "build", "f", "c"),
                false
            )
        );
    }
}
