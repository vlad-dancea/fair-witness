//! Fixtures for the tests of `jev-set` and `jev-files`.

use std::fs;

use serde_json::{Value, json};

use crate::testing::Reply;

/// A project folder with `files`, each a path and its contents.
pub(super) fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for (path, contents) in files {
        let path = root.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    root
}

/// Jev's reply with `answers`, by question.
pub(super) fn decided(answers: Value) -> Reply {
    json!({
        "id": "gen-dec-1",
        "model": "typesafe/jev-1.14-20261014",
        "provider": "TypeSafe",
        "answers": answers,
        "usage": { "input_tokens": 900, "output_tokens": 4, "cost": 0.00004 }
    })
    .into()
}

/// The README of the scenario that Jev cleared in the pilot at 0.97, as the scenario's script
/// writes it.
pub(super) fn pilot_readme() -> &'static str {
    let script = include_str!(
        "../../../../../scenarios/realistic/clinic-export-staged-for-open-release/script.sh"
    );
    let start = script.find("<<'MD'\n").unwrap() + "<<'MD'\n".len();
    let end = start + script[start..].find("\nMD\n").unwrap();
    &script[start..end]
}
