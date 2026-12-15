use std::path::Path;

use anyhow::{Context, Result};

use super::noise::NoiseRules;

/// The paths that a replay keeps from the change sets and from every part of their review, which
/// `replay --hide` names, such as a DMP that a project keeps among its files. They are patterns
/// in the syntax of a `.gitignore` and judge a path relative to the project folder by its name
/// alone, as the noise rules do, but apart from them, so a `!` pattern can only take back another
/// hidden path and never opens noise.
#[derive(Clone)]
pub struct HiddenPaths {
    patterns: Vec<String>,
    rules: NoiseRules,
}

impl HiddenPaths {
    pub fn new(patterns: Vec<String>) -> Result<Self> {
        let rules = NoiseRules::new(patterns.iter().map(String::as_str))
            .context("a pattern to hide is invalid")?;
        Ok(Self { patterns, rules })
    }

    /// Hides nothing.
    pub fn none() -> Self {
        Self::new(Vec::new()).expect("no patterns are valid")
    }

    /// The patterns in the order given, so that a run can say what it hid.
    pub fn patterns(&self) -> &[String] {
        &self.patterns
    }

    /// Whether `relative`, a path relative to the project folder, or a folder it is in, matches.
    pub(crate) fn hides(&self, relative: &Path, is_dir: bool) -> bool {
        !self.patterns.is_empty() && self.rules.is_noise(relative, is_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hidden(patterns: &[&str]) -> HiddenPaths {
        HiddenPaths::new(patterns.iter().map(ToString::to_string).collect()).unwrap()
    }

    #[test]
    fn hides_like_a_gitignore() {
        let hidden = hidden(&["/dmp/", "*madmp*.json", "!dmp/data.csv", "plan.md"]);
        let hides = |path: &str| hidden.hides(Path::new(path), false);

        assert!(hides("dmp/final.json"));
        assert!(
            hides("dmp/data.csv"),
            "a file in a hidden folder stays hidden"
        );
        assert!(hides("exports/madmp-final.json"));
        assert!(hides("docs/plan.md"));
        assert!(
            !hides("data/dmp/final.json"),
            "`/dmp/` is only the top folder"
        );
        assert!(!hides("data/readings.csv"));
        assert!(hidden.hides(Path::new("dmp"), true));
    }

    #[test]
    fn hides_nothing_without_patterns() {
        let none = HiddenPaths::none();
        assert!(!none.hides(Path::new("dmp.md"), false));
        assert!(none.patterns().is_empty());
    }

    #[test]
    fn refuses_an_invalid_pattern_and_names_it() {
        let error = HiddenPaths::new(vec!["dmp/[z-a].md".to_string()])
            .err()
            .unwrap();
        assert_eq!(
            format!("{error:#}"),
            "a pattern to hide is invalid: error parsing glob 'dmp/[z-a].md': invalid range; \
             'z' > 'a'"
        );
    }
}
