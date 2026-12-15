use std::path::{Path, PathBuf};

use anyhow::Result;

use super::hidden::HiddenPaths;
use super::noise::{NoiseRules, is_marked};
use crate::boundary::ReadBoundary;

/// Decides which paths in the project folder the watcher reports and the model's tools may read:
/// those outside the `ReadBoundary` that are not hidden and that the noise rules keep. Hidden
/// paths and noise rules can only add to what is skipped, so no rule can open the boundary.
#[derive(Clone)]
pub struct Filter {
    root: PathBuf,
    noise: NoiseRules,
    hidden: HiddenPaths,
}

impl Filter {
    /// With the project's noise rules, which `.fair-witness/ignore` can change.
    pub(crate) fn new(root: &Path) -> Result<Self> {
        Ok(Self::with(root, NoiseRules::of_project(root)?))
    }

    pub(crate) fn with(root: &Path, noise: NoiseRules) -> Self {
        Self {
            root: root.to_path_buf(),
            noise,
            hidden: HiddenPaths::none(),
        }
    }

    /// Also skips `hidden`.
    pub(crate) fn hiding(self, hidden: HiddenPaths) -> Self {
        Self { hidden, ..self }
    }

    /// Whether `relative`, a path relative to the project folder, is skipped because it is hidden.
    pub(crate) fn hides_relative(&self, relative: &Path, is_dir: bool) -> bool {
        self.hidden.hides(relative, is_dir)
    }

    pub(crate) fn skips(&self, path: &Path, is_dir: bool) -> bool {
        path.strip_prefix(&self.root)
            .is_ok_and(|relative| self.skips_relative(relative, is_dir))
    }

    /// Like `skips`, for a path relative to the project folder. A folder that no rule matches is
    /// skipped when it holds one of the noise `MARKERS`, such as a cache tag.
    pub(crate) fn skips_relative(&self, relative: &Path, is_dir: bool) -> bool {
        ReadBoundary::contains(relative)
            || self.hidden.hides(relative, is_dir)
            || self.noise.is_noise_where(relative, is_dir, |folder| {
                is_marked(&self.root.join(folder))
            })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::project::{DIR_NAME, IGNORE_FILE};

    const CACHE_TAG: &str = "CACHEDIR.TAG";

    fn filter(rules: &str) -> (tempfile::TempDir, Result<Filter>) {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join(DIR_NAME)).unwrap();
        fs::write(root.path().join(DIR_NAME).join(IGNORE_FILE), rules).unwrap();
        let filter = Filter::new(root.path());
        (root, filter)
    }

    #[test]
    fn reads_rules_like_git() {
        let (root, filter) = filter("!venv/\nscratch/\n!scratch/keep.csv\n");
        let filter = filter.unwrap();
        let skipped = |path: &str| filter.skips(&root.path().join(path), false);

        assert!(skipped("#notes.txt#"));
        assert!(!skipped("venv/answers.csv"));
        assert!(skipped("scratch/keep.csv"));
    }

    #[test]
    fn no_rule_opens_the_read_boundary() {
        let (root, filter) = filter(
            "!.fair-witness\n!.fair-witness/\n!.fair-witness/**\n!**/.fair-witness/**\n\
             !.git\n!.git/\n!.git/**\n!**/.git/**\n!*\n!**\n",
        );
        let filter = filter.unwrap();
        let skipped = |path: &str, is_dir| filter.skips(&root.path().join(path), is_dir);

        for path in [
            ".fair-witness",
            ".fair-witness/credentials.toml",
            "data/.fair-witness/log/x",
            ".git",
            ".git/config",
            "data/raw/.git/config",
        ] {
            assert!(skipped(path, false), "{path}");
            assert!(skipped(path, true), "{path}");
        }
        assert!(!skipped("data/a.csv", false));
        assert!(!skipped(".gitignore", false));
        assert!(!skipped("data/.git-credentials-example", false));
    }

    #[test]
    fn skips_folders_tagged_as_caches_unless_a_rule_keeps_them() {
        let (root, filter) = filter("!kept/\n");
        let filter = filter.unwrap();
        for (folder, tag) in [
            (
                "target",
                "Signature: 8a477f597d28d172789f06886806bc55\n# cargo\n",
            ),
            ("kept", "Signature: 8a477f597d28d172789f06886806bc55"),
            ("notes", "Signature: of the participants, scanned\n"),
        ] {
            fs::create_dir(root.path().join(folder)).unwrap();
            fs::write(root.path().join(folder).join(CACHE_TAG), tag).unwrap();
        }
        let skipped = |path: &str, is_dir| filter.skips(&root.path().join(path), is_dir);

        assert!(skipped("target", true));
        assert!(skipped("target/debug/app", false));
        assert!(!skipped("kept/model.bin", false));
        assert!(!skipped("notes", true));
        assert!(!skipped("notes/CACHEDIR.TAG", false));
    }

    #[cfg(unix)]
    #[test]
    fn trusts_only_a_tag_that_is_a_regular_file() {
        let (root, filter) = filter("");
        let filter = filter.unwrap();
        let root = root.path();
        for folder in ["cache", "linked", "piped"] {
            fs::create_dir(root.join(folder)).unwrap();
        }
        fs::write(
            root.join("cache").join(CACHE_TAG),
            "Signature: 8a477f597d28d172789f06886806bc55",
        )
        .unwrap();
        std::os::unix::fs::symlink(
            root.join("cache").join(CACHE_TAG),
            root.join("linked").join(CACHE_TAG),
        )
        .unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(root.join("piped").join(CACHE_TAG))
            .status()
            .unwrap();
        assert!(status.success());

        assert!(filter.skips(&root.join("cache/a.csv"), false));
        assert!(!filter.skips(&root.join("linked/a.csv"), false));
        assert!(!filter.skips(&root.join("piped/a.csv"), false));
    }

    #[test]
    fn skips_a_python_venv_whatever_its_name_unless_a_rule_keeps_it() {
        let (root, filter) = filter("!envs/kept/\n");
        let filter = filter.unwrap();
        for folder in ["envs/analysis", "envs/kept", "configs"] {
            fs::create_dir_all(root.path().join(folder)).unwrap();
        }
        let config = "home = /usr/bin\nversion = 3.12.3\n";
        fs::write(root.path().join("envs/analysis/pyvenv.cfg"), config).unwrap();
        fs::write(root.path().join("envs/kept/pyvenv.cfg"), config).unwrap();
        let skipped = |path: &str, is_dir| filter.skips(&root.path().join(path), is_dir);

        assert!(skipped("envs/analysis", true));
        assert!(skipped(
            "envs/analysis/lib/python3.12/site-packages/x.py",
            false
        ));
        assert!(!skipped("envs", true));
        assert!(!skipped("envs/kept/answers.csv", false));
        assert!(!skipped("configs/run.csv", false));
    }

    #[cfg(unix)]
    #[test]
    fn trusts_only_a_venv_config_that_is_a_regular_file() {
        let (root, filter) = filter("");
        let filter = filter.unwrap();
        let root = root.path();
        for folder in ["linked", "piped"] {
            fs::create_dir(root.join(folder)).unwrap();
        }
        fs::write(root.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        std::os::unix::fs::symlink(root.join("pyvenv.cfg"), root.join("linked/pyvenv.cfg"))
            .unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(root.join("piped/pyvenv.cfg"))
            .status()
            .unwrap();
        assert!(status.success());

        assert!(!filter.skips(&root.join("linked/a.csv"), false));
        assert!(!filter.skips(&root.join("piped/a.csv"), false));
    }

    #[test]
    fn names_the_ignore_file_when_a_rule_is_invalid() {
        let (root, filter) = filter("data/[z-a].csv\n");
        let message = format!("{:#}", filter.err().unwrap());

        let file = root.path().join(".fair-witness/ignore");
        assert_eq!(
            message,
            format!(
                "an ignore rule is invalid: {}: line 1: \
                 error parsing glob 'data/[z-a].csv': invalid range; 'z' > 'a'",
                file.display()
            )
        );
    }
}
