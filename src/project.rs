// SPDX-FileCopyrightText: 2026 Mike Coats <i.am@mikecoats.com>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Project Finder: finds projects on disk by their manifests.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use strum::IntoEnumIterator;

use crate::ecosystem::{Ecosystem, ParseError};
use crate::walk::{self, WalkError};

/// The result of searching a directory tree for projects.
#[derive(Debug, Default)]
pub(crate) struct ProjectFindings {
    /// Projects found, sorted by manifest path then ecosystem.
    pub projects: Vec<Project>,
    /// Errors met during the walk; the search carries on past them.
    pub errors: Vec<WalkError>,
}

/// Searches `root` recursively for projects of every supported ecosystem.
pub(crate) fn find_projects(root: &Path) -> ProjectFindings {
    let skip_dirs: Vec<&'static str> = Ecosystem::iter()
        .flat_map(|ecosystem| ecosystem.skip_dirs().iter().copied())
        .collect();
    let mut projects = Vec::new();
    let mut errors = Vec::new();

    for entry in walk::files(root, &skip_dirs) {
        let file = match entry {
            Ok(file) => file,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        let Some(file_name) = file.file_name() else {
            continue;
        };

        projects.extend(
            Ecosystem::iter()
                .filter(|ecosystem| ecosystem.is_manifest(file_name))
                .map(|ecosystem| Project::new(ecosystem, file.clone())),
        );
    }

    projects.sort();
    ProjectFindings { projects, errors }
}

/// A project found on disk, identified by its manifest file.
///
/// Projects sort by manifest path, then ecosystem, which is the order Wullie
/// prints them in.
/// The field order matters: the derived `Ord` compares fields top to bottom.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Project {
    manifest: PathBuf,
    ecosystem: Ecosystem,
}

impl Project {
    /// Creates a project from its manifest path.
    pub(crate) fn new(ecosystem: Ecosystem, manifest: PathBuf) -> Self {
        Self {
            manifest,
            ecosystem,
        }
    }

    /// The ecosystem this project belongs to.
    pub(crate) fn ecosystem(&self) -> Ecosystem {
        self.ecosystem
    }

    /// The manifest file that identified this project.
    pub(crate) fn manifest(&self) -> &Path {
        &self.manifest
    }

    /// Reads the manifest, refusing one larger than [`MAX_MANIFEST_SIZE`].
    pub(crate) fn read_manifest(&self) -> Result<String, ManifestError> {
        read_limited(&self.manifest, MAX_MANIFEST_SIZE).map_err(|source| ManifestError::Read {
            path: self.manifest.clone(),
            source,
        })
    }
}

/// An error reading or parsing a project manifest.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ManifestError {
    /// A project manifest could not be read.
    #[error("cannot read {}", path.display())]
    Read {
        /// The manifest that could not be read.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// A project manifest could not be parsed.
    #[error("cannot parse {}", path.display())]
    Parse {
        /// The manifest that could not be parsed.
        path: PathBuf,
        /// The underlying parse error.
        #[source]
        source: ParseError,
    },
}

/// The largest manifest Wullie reads, 16 MiB.
///
/// Real manifests are a few kilobytes, but the tree being searched may be
/// untrusted, and a huge file with a manifest's name would otherwise be read
/// whole into memory.
const MAX_MANIFEST_SIZE: u64 = 16 * 1024 * 1024;

/// Reads `path` as UTF-8, failing if it holds more than `limit` bytes.
///
/// Only `limit + 1` bytes are ever read, so the check holds even for a file
/// that grows while it is read.
fn read_limited(path: &Path, limit: u64) -> io::Result<String> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("manifest is larger than {} MiB", limit / (1024 * 1024)),
        ));
    }
    String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;

    use super::{Project, find_projects, read_limited};
    use crate::ecosystem::Ecosystem;

    fn create_manifest(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }

    fn project(ecosystem: Ecosystem, manifest: &Path) -> Project {
        Project::new(ecosystem, manifest.to_path_buf())
    }

    #[test]
    fn reads_a_manifest_up_to_the_limit() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("Cargo.toml");
        fs::write(&path, "12345678").unwrap();

        assert_eq!(read_limited(&path, 8).unwrap(), "12345678");
    }

    #[test]
    fn refuses_a_manifest_over_the_limit() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("Cargo.toml");
        fs::write(&path, vec![b'a'; 3 * 1024 * 1024 + 1]).unwrap();

        let error = read_limited(&path, 3 * 1024 * 1024).unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::FileTooLarge);
        assert_eq!(error.to_string(), "manifest is larger than 3 MiB");
    }

    #[test]
    fn refuses_a_manifest_that_is_not_utf8() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("Cargo.toml");
        fs::write(&path, b"\xff\xfe").unwrap();

        let error = read_limited(&path, 8).unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[cfg(unix)]
    #[test]
    fn skips_symbolic_links_to_manifests_and_directories() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let outside = temp.path().join("outside");
        create_manifest(&outside.join("Cargo.toml"));
        let tree = temp.path().join("tree");
        fs::create_dir(&tree).unwrap();
        symlink(outside.join("Cargo.toml"), tree.join("Cargo.toml")).unwrap();
        symlink(&outside, tree.join("linked")).unwrap();

        let findings = find_projects(&tree);

        assert!(findings.errors.is_empty(), "{:?}", findings.errors);
        assert!(findings.projects.is_empty(), "{:?}", findings.projects);
    }

    #[test]
    fn project_keeps_its_manifest_path() {
        let project = Project::new(
            Ecosystem::Rust,
            PathBuf::from("/projects/example/Cargo.toml"),
        );

        assert_eq!(
            project.manifest(),
            Path::new("/projects/example/Cargo.toml")
        );
        assert_eq!(project.ecosystem(), Ecosystem::Rust);
    }

    #[test]
    fn projects_sort_by_manifest_path() {
        let root_js = Project::new(Ecosystem::JavaScript, PathBuf::from("/a/package.json"));
        let root_rust = Project::new(Ecosystem::Rust, PathBuf::from("/a/Cargo.toml"));
        let member = Project::new(Ecosystem::Rust, PathBuf::from("/a/b/Cargo.toml"));
        let mut projects = vec![member.clone(), root_js.clone(), root_rust.clone()];

        projects.sort();

        assert_eq!(projects, vec![root_rust, member, root_js]);
    }

    #[test]
    fn finds_a_single_rust_project() {
        let temp = TempDir::new().unwrap();
        let manifest = temp.path().join("Cargo.toml");
        create_manifest(&manifest);

        let findings = find_projects(temp.path());

        assert!(findings.errors.is_empty());
        assert_eq!(findings.projects, vec![project(Ecosystem::Rust, &manifest)]);
    }

    #[test]
    fn finds_workspace_root_and_member_in_path_order() {
        let temp = TempDir::new().unwrap();
        let root_manifest = temp.path().join("Cargo.toml");
        let member_manifest = temp.path().join("crates/a/Cargo.toml");
        create_manifest(&root_manifest);
        create_manifest(&member_manifest);

        let findings = find_projects(temp.path());

        assert!(findings.errors.is_empty());
        assert_eq!(
            findings.projects,
            vec![
                project(Ecosystem::Rust, &root_manifest),
                project(Ecosystem::Rust, &member_manifest)
            ]
        );
    }

    #[test]
    fn does_not_find_manifests_under_target() {
        let temp = TempDir::new().unwrap();
        let root_manifest = temp.path().join("Cargo.toml");
        let target_manifest = temp.path().join("target/generated/Cargo.toml");
        create_manifest(&root_manifest);
        create_manifest(&target_manifest);

        let findings = find_projects(temp.path());

        assert!(findings.errors.is_empty());
        assert_eq!(
            findings.projects,
            vec![project(Ecosystem::Rust, &root_manifest)]
        );
    }

    #[test]
    fn respects_gitignore_through_project_finding() {
        let temp = TempDir::new().unwrap();
        let visible_manifest = temp.path().join("Cargo.toml");
        create_manifest(&visible_manifest);
        fs::write(temp.path().join(".gitignore"), "ignored/\n").unwrap();
        create_manifest(&temp.path().join("ignored/Cargo.toml"));

        let findings = find_projects(temp.path());

        assert!(findings.errors.is_empty());
        assert_eq!(
            findings.projects,
            vec![project(Ecosystem::Rust, &visible_manifest)]
        );
    }

    #[test]
    fn finds_a_python_project_by_pyproject() {
        let temp = TempDir::new().unwrap();
        let manifest = temp.path().join("app/pyproject.toml");
        create_manifest(&manifest);

        let findings = find_projects(temp.path());

        assert!(findings.errors.is_empty());
        assert_eq!(
            findings.projects,
            vec![project(Ecosystem::Python, &manifest)]
        );
    }

    #[test]
    fn finds_javascript_workspace_root_and_member_in_path_order() {
        let temp = TempDir::new().unwrap();
        let root_manifest = temp.path().join("package.json");
        let member_manifest = temp.path().join("packages/app/package.json");
        create_manifest(&root_manifest);
        create_manifest(&member_manifest);

        let findings = find_projects(temp.path());

        assert!(findings.errors.is_empty());
        assert_eq!(
            findings.projects,
            vec![
                project(Ecosystem::JavaScript, &root_manifest),
                project(Ecosystem::JavaScript, &member_manifest)
            ]
        );
    }

    #[test]
    fn does_not_find_manifests_inside_javascript_dependency_directories() {
        let temp = TempDir::new().unwrap();
        let root_manifest = temp.path().join("package.json");
        create_manifest(&root_manifest);
        create_manifest(&temp.path().join("node_modules/dep/package.json"));
        create_manifest(&temp.path().join("bower_components/dep/package.json"));

        let findings = find_projects(temp.path());

        assert!(findings.errors.is_empty());
        assert_eq!(
            findings.projects,
            vec![project(Ecosystem::JavaScript, &root_manifest)]
        );
    }

    #[test]
    fn prunes_directories_globally_across_ecosystems() {
        let temp = TempDir::new().unwrap();
        let rust_manifest = temp.path().join("Cargo.toml");
        let python_manifest = temp.path().join("pyproject.toml");
        let javascript_manifest = temp.path().join("package.json");
        create_manifest(&rust_manifest);
        create_manifest(&python_manifest);
        create_manifest(&javascript_manifest);
        create_manifest(&temp.path().join("node_modules/dep/Cargo.toml"));
        create_manifest(&temp.path().join("target/generated/package.json"));
        create_manifest(&temp.path().join("site-packages/dep/package.json"));
        create_manifest(&temp.path().join("bower_components/dep/pyproject.toml"));

        let findings = find_projects(temp.path());

        assert!(findings.errors.is_empty());
        assert_eq!(
            findings.projects,
            vec![
                project(Ecosystem::Rust, &rust_manifest),
                project(Ecosystem::JavaScript, &javascript_manifest),
                project(Ecosystem::Python, &python_manifest)
            ]
        );
    }

    #[test]
    fn does_not_find_legacy_python_projects() {
        let temp = TempDir::new().unwrap();
        create_manifest(&temp.path().join("setuppy/setup.py"));
        create_manifest(&temp.path().join("setupcfg/setup.cfg"));
        create_manifest(&temp.path().join("requirements/requirements.txt"));

        let findings = find_projects(temp.path());

        assert!(findings.errors.is_empty());
        assert!(findings.projects.is_empty(), "{:?}", findings.projects);
    }

    #[test]
    fn finds_both_ecosystems_in_one_directory() {
        let temp = TempDir::new().unwrap();
        let cargo = temp.path().join("Cargo.toml");
        let pyproject = temp.path().join("pyproject.toml");
        create_manifest(&cargo);
        create_manifest(&pyproject);

        let findings = find_projects(temp.path());

        assert!(findings.errors.is_empty());
        assert_eq!(
            findings.projects,
            vec![
                project(Ecosystem::Rust, &cargo),
                project(Ecosystem::Python, &pyproject)
            ]
        );
    }

    #[test]
    fn does_not_find_manifests_inside_virtualenvs() {
        let temp = TempDir::new().unwrap();
        let root_manifest = temp.path().join("pyproject.toml");
        create_manifest(&root_manifest);
        create_manifest(
            &temp
                .path()
                .join("venv/lib/python3.13/site-packages/dep/pyproject.toml"),
        );
        create_manifest(&temp.path().join(".venv/lib/dep/pyproject.toml"));

        let findings = find_projects(temp.path());

        assert!(findings.errors.is_empty());
        assert_eq!(
            findings.projects,
            vec![project(Ecosystem::Python, &root_manifest)]
        );
    }

    #[test]
    fn finds_nothing_in_an_empty_directory() {
        let temp = TempDir::new().unwrap();

        let findings = find_projects(temp.path());

        assert!(findings.errors.is_empty());
        assert!(findings.projects.is_empty(), "{:?}", findings.projects);
    }

    #[cfg(unix)]
    #[test]
    fn reports_unreadable_directories_and_continues() {
        use std::os::unix::fs::PermissionsExt;

        /// Restores directory permissions on drop, so `TempDir` can clean up even if the test panics.
        struct RestorePermissions<'a>(&'a Path);

        impl Drop for RestorePermissions<'_> {
            fn drop(&mut self) {
                let _ = fs::set_permissions(self.0, fs::Permissions::from_mode(0o700));
            }
        }

        let temp = TempDir::new().unwrap();
        let unreadable = temp.path().join("unreadable");
        fs::create_dir_all(&unreadable).unwrap();
        let visible_manifest = temp.path().join("visible/Cargo.toml");
        create_manifest(&visible_manifest);
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o0)).unwrap();
        let _restore = RestorePermissions(&unreadable);

        // Running as root ignores permissions, so there is nothing to test.
        if fs::read_dir(&unreadable).is_ok() {
            return;
        }

        let findings = find_projects(temp.path());

        assert!(!findings.errors.is_empty());
        assert_eq!(
            findings.projects,
            vec![project(Ecosystem::Rust, &visible_manifest)]
        );
    }
}
