// SPDX-FileCopyrightText: 2026 Mike Coats <i.am@mikecoats.com>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The per-ecosystem rules for manifests, versions and pins.
//!
//! [`Ecosystem`] dispatches to one module per ecosystem, and the helpers here
//! are shared by those modules.
//!
//! The types those rules work with ([`Dependency`], [`Release`],
//! [`Outdated`], [`Update`] and their errors) live here too, so this module
//! depends on no other part of Wullie, and every stage depends on it.

mod javascript;
mod python;
mod rust;

use std::ffi::OsStr;

use strum::{Display, EnumIter};

/// A language ecosystem whose projects Wullie can find.
///
/// Each ecosystem's rules live in its own module; the methods here dispatch to
/// them, so adding a variant fails to compile until every stage handles it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Display, EnumIter)]
#[strum(serialize_all = "lowercase")]
pub(crate) enum Ecosystem {
    /// Cargo projects, with releases from crates.io.
    Rust,
    /// `pyproject.toml` projects, with releases from PyPI.
    Python,
    /// `package.json` projects, with releases from npm.
    JavaScript,
}

impl Ecosystem {
    /// Normalizes a package name according to this ecosystem's rules.
    pub(crate) fn normalize_name(self, name: &str) -> String {
        match self {
            Self::Rust => rust::normalize_name(name),
            Self::Python => python::normalize_name(name),
            Self::JavaScript => javascript::normalize_name(name),
        }
    }

    /// Returns whether a file with this name marks a project of this ecosystem.
    pub(crate) fn is_manifest(self, file_name: &OsStr) -> bool {
        match self {
            Self::Rust => rust::is_manifest(file_name),
            Self::Python => python::is_manifest(file_name),
            Self::JavaScript => javascript::is_manifest(file_name),
        }
    }

    /// Directory names that are never searched for projects of any ecosystem.
    pub(crate) fn skip_dirs(self) -> &'static [&'static str] {
        match self {
            Self::Rust => rust::SKIP_DIRS,
            Self::Python => python::SKIP_DIRS,
            Self::JavaScript => javascript::SKIP_DIRS,
        }
    }

    /// Parses dependencies from a manifest's contents.
    ///
    /// # Errors
    ///
    /// Fails if the manifest can't be parsed, or a dependency section or
    /// entry is malformed.
    pub(crate) fn dependencies(self, contents: &str) -> Result<Vec<Dependency>, ParseError> {
        match self {
            Self::Rust => rust::dependencies(contents),
            Self::Python => python::dependencies(contents),
            Self::JavaScript => javascript::dependencies(contents),
        }
    }

    /// Returns outdated-version details for a requirement and its releases.
    ///
    /// # Errors
    ///
    /// Fails if the requirement is invalid, or no non-yanked release matches it.
    pub(crate) fn outdated(
        self,
        requirement: &str,
        releases: &[Release],
    ) -> Result<Option<Outdated>, CompareError> {
        match self {
            Self::Rust => rust::outdated(requirement, releases),
            Self::Python => python::outdated(requirement, releases),
            Self::JavaScript => javascript::outdated(requirement, releases),
        }
    }

    /// Pins dependencies in a manifest to the selected release versions.
    ///
    /// # Errors
    ///
    /// Fails if the manifest can't be parsed, or a dependency section or
    /// entry is malformed.
    pub(crate) fn pin(self, contents: &str, updates: &[Update]) -> Result<String, ParseError> {
        match self {
            Self::Rust => rust::pin(contents, updates),
            Self::Python => python::pin(contents, updates),
            Self::JavaScript => javascript::pin(contents, updates),
        }
    }
}

/// A dependency with a version requirement, regardless of optionality or ecosystem-specific category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Dependency {
    /// The dependency's package name, which may differ from its manifest key when renamed.
    pub name: String,
    /// The version requirement exactly as written in the manifest.
    pub requirement: String,
}

impl Dependency {
    /// Creates a dependency from its package name and manifest requirement.
    pub(crate) fn new(name: impl Into<String>, requirement: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            requirement: requirement.into(),
        }
    }
}

/// A published release and whether its registry has yanked it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Release {
    /// The release version as reported by its registry.
    pub version: String,
    /// Whether the release has been yanked.
    pub yanked: bool,
}

/// The lowest matching and newest release when a requirement is out of date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Outdated {
    /// The lowest published non-yanked release matching the requirement.
    pub lowest: String,
    /// The newest published non-yanked release.
    pub latest: String,
}

/// A dependency found to be out of date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Update {
    /// The dependency as declared in its manifest.
    pub dependency: Dependency,
    /// The releases that make it out of date.
    pub versions: Outdated,
}

/// Parses the version of every non-yanked release with `parse`, keeping the
/// registry's own spelling alongside, and skipping versions it can't parse.
fn published<V>(releases: &[Release], parse: impl Fn(&str) -> Option<V>) -> Vec<(V, &str)> {
    releases
        .iter()
        .filter(|release| !release.yanked)
        .filter_map(|release| Some((parse(&release.version)?, release.version.as_str())))
        .collect()
}

/// Compares the lowest of `versions` matching a requirement with the newest
/// one that may count as the latest release.
///
/// This is the rule each ecosystem shares; they differ only in how they parse
/// versions and requirements, and in which pre-releases they consider.
fn outdated<V: Ord>(
    versions: &[(V, &str)],
    matches: impl Fn(&V) -> bool,
    may_be_latest: impl Fn(&V) -> bool,
) -> Result<Option<Outdated>, CompareError> {
    let lowest = versions
        .iter()
        .filter(|(version, _)| matches(version))
        .min_by(|(left, _), (right, _)| left.cmp(right))
        .ok_or_else(CompareError::no_matching_release)?;
    let latest = versions
        .iter()
        .filter(|(version, _)| may_be_latest(version))
        .max_by(|(left, _), (right, _)| left.cmp(right))
        .ok_or_else(CompareError::no_matching_release)?;

    Ok((lowest.0 < latest.0).then(|| Outdated {
        lowest: lowest.1.to_owned(),
        latest: latest.1.to_owned(),
    }))
}

/// An error comparing a requirement with published releases.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub(crate) struct CompareError(CompareErrorKind);

#[derive(Debug, thiserror::Error)]
enum CompareErrorKind {
    #[error("invalid version requirement")]
    InvalidRequirement(#[source] semver::Error),
    #[error("invalid version requirement")]
    InvalidPythonRequirement(#[source] pep440_rs::VersionSpecifiersParseError),
    #[error("invalid version requirement")]
    InvalidJavaScriptRequirement(#[source] nodejs_semver::SemverError),
    #[error("no non-yanked release matches the requirement")]
    NoMatchingRelease,
}

impl CompareError {
    pub(crate) fn invalid_requirement(source: semver::Error) -> Self {
        Self(CompareErrorKind::InvalidRequirement(source))
    }

    pub(crate) fn invalid_python_requirement(
        source: pep440_rs::VersionSpecifiersParseError,
    ) -> Self {
        Self(CompareErrorKind::InvalidPythonRequirement(source))
    }

    pub(crate) fn invalid_javascript_requirement(source: nodejs_semver::SemverError) -> Self {
        Self(CompareErrorKind::InvalidJavaScriptRequirement(source))
    }

    pub(crate) fn no_matching_release() -> Self {
        Self(CompareErrorKind::NoMatchingRelease)
    }
}

/// An error parsing a dependency manifest.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub(crate) struct ParseError(ParseErrorKind);

#[derive(Debug, thiserror::Error)]
enum ParseErrorKind {
    #[error(transparent)]
    Toml(toml_edit::TomlError),
    #[error(transparent)]
    Json(serde_json::Error),
    #[error("`{field}` must be {expected}")]
    InvalidField {
        field: String,
        expected: &'static str,
    },
    #[error("dependency `{0}` has no version, path, git, or workspace source")]
    MissingSource(String),
}

impl ParseError {
    pub(crate) fn toml(source: toml_edit::TomlError) -> Self {
        Self(ParseErrorKind::Toml(source))
    }

    pub(crate) fn json(source: serde_json::Error) -> Self {
        Self(ParseErrorKind::Json(source))
    }

    pub(crate) fn invalid_field(field: impl Into<String>, expected: &'static str) -> Self {
        Self(ParseErrorKind::InvalidField {
            field: field.into(),
            expected,
        })
    }

    pub(crate) fn missing_source(name: &str) -> Self {
        Self(ParseErrorKind::MissingSource(name.to_owned()))
    }
}

/// Keeps the line endings and any byte-order mark of `original` in `edited`.
///
/// `toml_edit` uses `\n`, regardless of the source strings. Without this step,
/// a CRLF-rich manifest would report diffs on every line due to these line
/// ending changes. This ensures the diff is update focused and noise-free.
///
/// `toml_edit` also drops a leading byte-order mark, which would otherwise
/// show up as an unrelated change to the first line.
fn restore_layout(original: &str, edited: &str) -> String {
    let (bom, original) = split_bom(original);
    let (_, edited) = split_bom(edited);
    let mut restored = String::with_capacity(bom.len() + edited.len());
    restored.push_str(bom);

    let original_lines = original.split_inclusive('\n');
    let edited_lines = edited.split_inclusive('\n');
    if original_lines.clone().count() != edited_lines.clone().count() {
        restored.push_str(edited);
        return restored;
    }

    for (original_line, edited_line) in original_lines.zip(edited_lines) {
        restored.push_str(split_line_ending(edited_line).0);
        restored.push_str(split_line_ending(original_line).1);
    }
    restored
}

/// Splits off a leading UTF-8 byte-order mark, returning it (or `""`) and the
/// rest of `contents`.
///
/// Editors on Windows often add one. TOML allows it, and npm skips it in
/// `package.json`, so Wullie accepts and keeps it too.
fn split_bom(contents: &str) -> (&str, &str) {
    let rest = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    contents.split_at(contents.len() - rest.len())
}

/// Splits a line into its content and its ending: `\r\n`, `\n`, or nothing.
fn split_line_ending(line: &str) -> (&str, &str) {
    let content = line
        .strip_suffix('\n')
        .map_or(line, |line| line.strip_suffix('\r').unwrap_or(line));
    line.split_at(content.len())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use strum::IntoEnumIterator;

    use std::error::Error as StdError;

    use super::{
        Dependency, Ecosystem, Outdated, ParseError, Release, Update, restore_layout, split_bom,
    };

    #[test]
    fn restores_crlf_endings() {
        assert_eq!(
            restore_layout("a = 1\r\nb = 2\r\n", "a = 1\nb = 3\n"),
            "a = 1\r\nb = 3\r\n"
        );
    }

    #[test]
    fn restores_mixed_endings_line_by_line() {
        assert_eq!(
            restore_layout("a\r\nb\nc\r\n", "a\nB\nc\n"),
            "a\r\nB\nc\r\n"
        );
    }

    #[test]
    fn restores_a_missing_final_newline() {
        assert_eq!(restore_layout("a\nb", "a\nB\n"), "a\nB");
        assert_eq!(restore_layout("a\r\nb", "a\nB\n"), "a\r\nB");
    }

    #[test]
    fn keeps_crlf_already_present_in_the_edited_text() {
        assert_eq!(
            restore_layout("s = \"\"\"\r\nx\"\"\"\r\n", "s = \"\"\"\r\nx\"\"\"\n"),
            "s = \"\"\"\r\nx\"\"\"\r\n"
        );
    }

    #[test]
    fn leaves_lf_text_unchanged() {
        assert_eq!(restore_layout("a\nb\n", "a\nB\n"), "a\nB\n");
        assert_eq!(restore_layout("", ""), "");
    }

    #[test]
    fn returns_edited_text_when_line_counts_differ() {
        assert_eq!(restore_layout("a\r\nb\r\n", "a\n"), "a\n");
    }

    #[test]
    fn restores_a_byte_order_mark() {
        assert_eq!(
            restore_layout("\u{feff}a\r\nb\r\n", "a\nB\n"),
            "\u{feff}a\r\nB\r\n"
        );
        assert_eq!(restore_layout("\u{feff}a\n", "\u{feff}A\n"), "\u{feff}A\n");
        assert_eq!(restore_layout("a\n", "A\n"), "A\n");
    }

    #[test]
    fn splits_off_only_a_leading_byte_order_mark() {
        assert_eq!(split_bom("\u{feff}{}"), ("\u{feff}", "{}"));
        assert_eq!(split_bom("{}\u{feff}"), ("", "{}\u{feff}"));
        assert_eq!(split_bom(""), ("", ""));
    }

    #[test]
    fn ecosystem_displays_as_output_label() {
        assert_eq!(Ecosystem::Rust.to_string(), "rust");
        assert_eq!(Ecosystem::Python.to_string(), "python");
        assert_eq!(Ecosystem::JavaScript.to_string(), "javascript");
    }

    #[test]
    fn iterates_every_ecosystem() {
        assert_eq!(
            Ecosystem::iter().collect::<Vec<_>>(),
            vec![Ecosystem::Rust, Ecosystem::Python, Ecosystem::JavaScript]
        );
    }

    #[test]
    fn normalizes_names_per_ecosystem() {
        assert_eq!(Ecosystem::Rust.normalize_name("Foo_Bar"), "foo_bar");
        assert_eq!(Ecosystem::Python.normalize_name("Foo_Bar"), "foo-bar");
        assert_eq!(Ecosystem::Python.normalize_name("FOO--bar"), "foo-bar");
        assert_eq!(Ecosystem::JavaScript.normalize_name("Foo_Bar"), "Foo_Bar");
    }

    #[test]
    fn rust_dispatches_to_its_module() {
        assert!(Ecosystem::Rust.is_manifest(OsStr::new("Cargo.toml")));
        assert_eq!(Ecosystem::Rust.skip_dirs(), &["target"]);
    }

    #[test]
    fn python_dispatches_to_its_module() {
        assert!(Ecosystem::Python.is_manifest(OsStr::new("pyproject.toml")));
        assert!(!Ecosystem::Python.is_manifest(OsStr::new("Cargo.toml")));
        assert!(Ecosystem::Python.skip_dirs().contains(&"site-packages"));
    }

    #[test]
    fn javascript_dispatches_to_its_module() {
        assert!(Ecosystem::JavaScript.is_manifest(OsStr::new("package.json")));
        assert!(!Ecosystem::JavaScript.is_manifest(OsStr::new("package-lock.json")));
        assert_eq!(
            Ecosystem::JavaScript.skip_dirs(),
            &["node_modules", "bower_components"]
        );
    }

    #[test]
    fn python_dispatches_dependency_parsing_and_toml_errors() {
        assert_eq!(
            Ecosystem::Python
                .dependencies("[project]\ndependencies = ['requests>=2']")
                .unwrap(),
            vec![Dependency::new("requests", ">=2")]
        );
        assert!(Ecosystem::Python.dependencies("invalid toml").is_err());
    }

    #[test]
    fn javascript_dispatches_dependency_parsing_and_json_errors() {
        assert_eq!(
            Ecosystem::JavaScript
                .dependencies(r#"{"dependencies":{"example":"^1"}}"#)
                .unwrap(),
            vec![Dependency::new("example", "^1")]
        );
        assert!(Ecosystem::JavaScript.dependencies("invalid json").is_err());
    }

    #[test]
    fn javascript_dispatches_outdated_checks_to_its_module() {
        let releases = [
            Release {
                version: "1.0.0".to_owned(),
                yanked: false,
            },
            Release {
                version: "1.2.0".to_owned(),
                yanked: false,
            },
        ];

        assert_eq!(
            Ecosystem::JavaScript.outdated("1.0.0", &releases).unwrap(),
            Some(Outdated {
                lowest: "1.0.0".to_owned(),
                latest: "1.2.0".to_owned(),
            })
        );
    }

    #[test]
    fn pins_rust_python_and_javascript_manifests() {
        let contents = "[dependencies]\nexample = \"1\"\n";
        let updates = [Update {
            dependency: Dependency::new("example", "1"),
            versions: Outdated {
                lowest: "1.0.0".to_owned(),
                latest: "1.2.0".to_owned(),
            },
        }];

        assert_eq!(
            Ecosystem::Rust.pin(contents, &updates).unwrap(),
            "[dependencies]\nexample = \"=1.2.0\"\n"
        );
        let python_contents = "[project]\ndependencies = [\"example>=1\"]\n";
        let python_updates = [Update {
            dependency: Dependency::new("example", ">=1"),
            versions: Outdated {
                lowest: "1.0".to_owned(),
                latest: "1.2.0".to_owned(),
            },
        }];
        assert_eq!(
            Ecosystem::Python
                .pin(python_contents, &python_updates)
                .unwrap(),
            "[project]\ndependencies = [\"example==1.2.0\"]\n"
        );
        let javascript_contents = "{\"dependencies\": {\"example\": \"1\"}}\n";
        assert_eq!(
            Ecosystem::JavaScript
                .pin(javascript_contents, &updates)
                .unwrap(),
            "{\"dependencies\": {\"example\": \"1.2.0\"}}\n"
        );
    }

    #[test]
    fn parse_error_preserves_display_and_source() {
        let inner = "[broken".parse::<toml_edit::DocumentMut>().unwrap_err();
        let display = inner.to_string();
        let source = StdError::source(&inner).map(ToString::to_string);
        let error = ParseError::toml(inner);

        assert_eq!(error.to_string(), display);
        assert_eq!(StdError::source(&error).map(ToString::to_string), source);
    }

    #[test]
    fn invalid_field_error_describes_the_expected_shape() {
        let error = ParseError::invalid_field("dependencies.example", "a string or table");

        assert_eq!(
            error.to_string(),
            "`dependencies.example` must be a string or table"
        );
    }
}
