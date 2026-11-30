// SPDX-FileCopyrightText: 2026 Mike Coats <i.am@mikecoats.com>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Update Finder: compares each dependency's requirement with the
//! releases published to its registry.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::dependency::ProjectDependencies;
use crate::ecosystem::{CompareError, Ecosystem, Release, Update};
use crate::project::Project;
use crate::registry::{Registry, RegistryError, SkipReason};

/// Outdated dependencies belonging to one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectUpdates {
    /// The project whose dependencies need updates.
    pub project: Project,
    /// Outdated dependencies in Dependency Finder order.
    pub updates: Vec<Update>,
}

/// Results from checking project dependencies against their registries.
#[derive(Debug, Default)]
pub(crate) struct UpdateFindings {
    /// Projects with outdated dependencies, in input order.
    pub projects: Vec<ProjectUpdates>,
    /// Lookup and comparison errors; other dependencies are still checked.
    pub errors: Vec<UpdateError>,
}

/// An error looking up or comparing a dependency's releases.
#[derive(Debug, thiserror::Error)]
pub(crate) enum UpdateError {
    /// A registry lookup failed for this package.
    ///
    /// Each package is looked up once, so this names the first manifest that
    /// needs it; other manifests needing it are skipped without a warning.
    #[error("cannot look up {name} for {}", manifest.display())]
    Lookup {
        /// The dependency name that could not be looked up.
        name: String,
        /// The first manifest that declares the dependency.
        manifest: PathBuf,
        /// The registry error.
        #[source]
        source: RegistryError,
    },
    /// Lookups skipped, without a request, because their registry couldn't
    /// be reached or asked for a longer wait than Wullie makes.
    ///
    /// The lookup that found this out is reported on its own, as a
    /// [`UpdateError::Lookup`], and every later one is counted here, so a
    /// registry that is down or rate limited gives two warnings rather than
    /// one per package.
    #[error(
        "skipped {count} more {} on {registry} because it {}",
        if *count == 1 { "lookup" } else { "lookups" },
        reason.because()
    )]
    Skipped {
        /// The registry's host.
        registry: String,
        /// Why its lookups were skipped.
        reason: SkipReason,
        /// How many lookups were skipped.
        count: usize,
    },
    /// A dependency requirement could not be compared with its releases.
    #[error("cannot check {name} {requirement} in {}", manifest.display())]
    Compare {
        /// The dependency name that could not be checked.
        name: String,
        /// The manifest that declares the dependency.
        manifest: PathBuf,
        /// The requirement that could not be checked.
        requirement: String,
        /// The comparison error.
        #[source]
        source: CompareError,
    },
}

/// Finds outdated dependencies, fetching each ecosystem/package pair once.
pub(crate) fn find_updates(
    projects: &[ProjectDependencies],
    registry: &dyn Registry,
) -> UpdateFindings {
    let mut findings = UpdateFindings::default();
    let mut cache: HashMap<(Ecosystem, String), Option<Vec<Release>>> = HashMap::new();
    // Lookups skipped per registry and reason, in the order first skipped.
    let mut skipped: Vec<(String, SkipReason, usize)> = Vec::new();

    for project in projects {
        let ecosystem = project.project.ecosystem();
        let mut updates = Vec::new();

        for dependency in &project.dependencies {
            let key = (ecosystem, ecosystem.normalize_name(&dependency.name));
            // A failed lookup is cached as `None`, so it's reported once and
            // later uses of the same package are skipped quietly.
            let releases = cache.entry(key).or_insert_with(|| {
                registry
                    .releases(ecosystem, &dependency.name)
                    .map_err(|source| match source.skipped_registry() {
                        Some((registry, reason)) => count_skipped(&mut skipped, registry, reason),
                        None => findings.errors.push(UpdateError::Lookup {
                            name: dependency.name.clone(),
                            manifest: project.project.manifest().to_path_buf(),
                            source,
                        }),
                    })
                    .ok()
            });
            let Some(releases) = releases.as_deref() else {
                continue;
            };
            match ecosystem.outdated(&dependency.requirement, releases) {
                Ok(Some(versions)) => updates.push(Update {
                    dependency: dependency.clone(),
                    versions,
                }),
                Ok(None) => {}
                Err(source) => findings.errors.push(UpdateError::Compare {
                    name: dependency.name.clone(),
                    manifest: project.project.manifest().to_path_buf(),
                    requirement: dependency.requirement.clone(),
                    source,
                }),
            }
        }

        if !updates.is_empty() {
            findings.projects.push(ProjectUpdates {
                project: project.project.clone(),
                updates,
            });
        }
    }

    findings
        .errors
        .extend(
            skipped
                .into_iter()
                .map(|(registry, reason, count)| UpdateError::Skipped {
                    registry,
                    reason,
                    count,
                }),
        );
    findings
}

/// Counts one more lookup skipped on `registry` for `reason`.
fn count_skipped(
    skipped: &mut Vec<(String, SkipReason, usize)>,
    registry: &str,
    reason: SkipReason,
) {
    match skipped
        .iter_mut()
        .find(|(name, why, _)| name == registry && *why == reason)
    {
        Some((_, _, count)) => *count += 1,
        None => skipped.push((registry.to_owned(), reason, 1)),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    use crate::dependency::ProjectDependencies;
    use crate::ecosystem::{Dependency, Ecosystem, Outdated, Release, Update};
    use crate::project::Project;
    use crate::registry::{Registry, RegistryError, SkipReason};

    use super::{ProjectUpdates, UpdateError, find_updates};

    #[derive(Default)]
    struct FakeRegistry {
        releases: HashMap<(Ecosystem, String), Vec<Release>>,
        calls: RefCell<HashMap<(Ecosystem, String), usize>>,
        /// Packages whose lookup is skipped, with the registry and reason.
        skipped: HashMap<(Ecosystem, String), (&'static str, SkipReason)>,
    }

    impl FakeRegistry {
        fn set_releases(&mut self, ecosystem: Ecosystem, name: &str, versions: &[(&str, bool)]) {
            self.releases.insert(
                (ecosystem, ecosystem.normalize_name(name)),
                versions
                    .iter()
                    .map(|(version, yanked)| Release {
                        version: (*version).to_owned(),
                        yanked: *yanked,
                    })
                    .collect(),
            );
        }

        fn calls(&self, ecosystem: Ecosystem, name: &str) -> usize {
            self.calls
                .borrow()
                .get(&(ecosystem, ecosystem.normalize_name(name)))
                .copied()
                .unwrap_or_default()
        }
    }

    impl Registry for FakeRegistry {
        fn releases(
            &self,
            ecosystem: Ecosystem,
            name: &str,
        ) -> Result<Vec<Release>, RegistryError> {
            let name = ecosystem.normalize_name(name);
            *self
                .calls
                .borrow_mut()
                .entry((ecosystem, name.clone()))
                .or_default() += 1;
            if let Some((registry, reason)) = self.skipped.get(&(ecosystem, name.clone())) {
                return Err(RegistryError::skipped(registry, *reason));
            }
            self.releases
                .get(&(ecosystem, name))
                .cloned()
                .ok_or_else(RegistryError::not_found)
        }
    }

    fn project(path: &str) -> Project {
        project_for(Ecosystem::Rust, path)
    }

    fn project_for(ecosystem: Ecosystem, path: &str) -> Project {
        Project::new(ecosystem, PathBuf::from(path))
    }

    fn project_dependencies(path: &str, dependencies: &[(&str, &str)]) -> ProjectDependencies {
        project_dependencies_for(Ecosystem::Rust, path, dependencies)
    }

    fn project_dependencies_for(
        ecosystem: Ecosystem,
        path: &str,
        dependencies: &[(&str, &str)],
    ) -> ProjectDependencies {
        ProjectDependencies {
            project: project_for(ecosystem, path),
            dependencies: dependencies
                .iter()
                .map(|(name, requirement)| Dependency::new(*name, *requirement))
                .collect(),
        }
    }

    fn update(name: &str, requirement: &str, lowest: &str, latest: &str) -> Update {
        Update {
            dependency: Dependency::new(name, requirement),
            versions: Outdated {
                lowest: lowest.to_owned(),
                latest: latest.to_owned(),
            },
        }
    }

    #[test]
    fn fetches_a_crate_shared_by_projects_once_and_preserves_input_order() {
        let mut registry = FakeRegistry::default();
        registry.set_releases(
            Ecosystem::Rust,
            "shared",
            &[("1.0.0", false), ("1.2.0", false)],
        );
        let projects = vec![
            project_dependencies("/z/Cargo.toml", &[("Shared", "1")]),
            project_dependencies("/a/Cargo.toml", &[("shared", "=1.0.0")]),
        ];

        let findings = find_updates(&projects, &registry);

        assert!(findings.errors.is_empty());
        assert_eq!(registry.calls(Ecosystem::Rust, "shared"), 1);
        assert_eq!(
            findings.projects,
            vec![
                ProjectUpdates {
                    project: project("/z/Cargo.toml"),
                    updates: vec![update("Shared", "1", "1.0.0", "1.2.0")],
                },
                ProjectUpdates {
                    project: project("/a/Cargo.toml"),
                    updates: vec![update("shared", "=1.0.0", "1.0.0", "1.2.0")],
                },
            ]
        );
    }

    #[test]
    fn drops_current_dependencies_and_projects_without_updates() {
        let mut registry = FakeRegistry::default();
        registry.set_releases(
            Ecosystem::Rust,
            "current",
            &[("1.0.0", false), ("1.2.0", false)],
        );
        registry.set_releases(
            Ecosystem::Rust,
            "old",
            &[("1.0.0", false), ("1.2.0", false)],
        );
        let projects = vec![
            project_dependencies("/empty/Cargo.toml", &[("current", "=1.2.0")]),
            project_dependencies("/mixed/Cargo.toml", &[("current", "=1.2.0"), ("old", "1")]),
        ];

        let findings = find_updates(&projects, &registry);

        assert!(findings.errors.is_empty());
        assert_eq!(findings.projects.len(), 1);
        assert_eq!(findings.projects[0].project, project("/mixed/Cargo.toml"));
        assert_eq!(
            findings.projects[0].updates,
            vec![update("old", "1", "1.0.0", "1.2.0")]
        );
    }

    #[test]
    fn javascript_requirements_follow_npm_range_rules() {
        let mut registry = FakeRegistry::default();
        registry.set_releases(
            Ecosystem::JavaScript,
            "lodash",
            &[("4.17.0", false), ("4.17.21", false)],
        );
        let projects = vec![project_dependencies_for(
            Ecosystem::JavaScript,
            "/javascript/package.json",
            &[("lodash", "4.17.0"), ("lodash", "4.17.21")],
        )];

        let findings = find_updates(&projects, &registry);

        assert!(findings.errors.is_empty());
        assert_eq!(registry.calls(Ecosystem::JavaScript, "lodash"), 1);
        assert_eq!(
            findings.projects,
            vec![ProjectUpdates {
                project: project_for(Ecosystem::JavaScript, "/javascript/package.json"),
                updates: vec![update("lodash", "4.17.0", "4.17.0", "4.17.21")],
            }]
        );
    }

    #[test]
    fn python_name_variants_share_one_registry_lookup() {
        let mut registry = FakeRegistry::default();
        registry.set_releases(
            Ecosystem::Python,
            "foo-bar",
            &[("1.0", false), ("1.2", false)],
        );
        let projects = vec![
            project_dependencies_for(
                Ecosystem::Python,
                "/first/pyproject.toml",
                &[("Foo_Bar", ">=1.0")],
            ),
            project_dependencies_for(
                Ecosystem::Python,
                "/second/pyproject.toml",
                &[("foo.bar", "")],
            ),
        ];

        let findings = find_updates(&projects, &registry);

        assert!(findings.errors.is_empty());
        assert_eq!(registry.calls(Ecosystem::Python, "FOO--bar"), 1);
        assert_eq!(
            findings.projects,
            vec![
                ProjectUpdates {
                    project: project_for(Ecosystem::Python, "/first/pyproject.toml"),
                    updates: vec![update("Foo_Bar", ">=1.0", "1.0", "1.2")],
                },
                ProjectUpdates {
                    project: project_for(Ecosystem::Python, "/second/pyproject.toml"),
                    updates: vec![update("foo.bar", "", "1.0", "1.2")],
                },
            ]
        );
    }

    #[test]
    fn same_package_name_is_looked_up_separately_per_ecosystem() {
        let mut registry = FakeRegistry::default();
        registry.set_releases(
            Ecosystem::Rust,
            "shared",
            &[("1.0.0", false), ("1.2.0", false)],
        );
        registry.set_releases(
            Ecosystem::Python,
            "shared",
            &[("1.0", false), ("1.2", false)],
        );
        registry.set_releases(
            Ecosystem::JavaScript,
            "shared",
            &[("1.0.0", false), ("1.2.0", false)],
        );
        let projects = vec![
            project_dependencies("/rust/Cargo.toml", &[("shared", "*")]),
            project_dependencies_for(
                Ecosystem::Python,
                "/python/pyproject.toml",
                &[("shared", "")],
            ),
            project_dependencies_for(
                Ecosystem::JavaScript,
                "/javascript/package.json",
                &[("shared", "^1")],
            ),
        ];

        let findings = find_updates(&projects, &registry);

        assert!(findings.errors.is_empty());
        assert_eq!(registry.calls(Ecosystem::Rust, "shared"), 1);
        assert_eq!(registry.calls(Ecosystem::Python, "shared"), 1);
        assert_eq!(registry.calls(Ecosystem::JavaScript, "shared"), 1);
        assert_eq!(findings.projects.len(), 3);
    }

    #[test]
    fn caches_lookup_failures_and_continues_with_other_crates() {
        let mut registry = FakeRegistry::default();
        registry.set_releases(
            Ecosystem::Rust,
            "valid",
            &[("1.0.0", false), ("1.2.0", false)],
        );
        let projects = vec![
            project_dependencies("/first/Cargo.toml", &[("missing", "1"), ("valid", "1")]),
            project_dependencies("/second/Cargo.toml", &[("missing", "2")]),
        ];

        let findings = find_updates(&projects, &registry);

        assert_eq!(registry.calls(Ecosystem::Rust, "missing"), 1);
        assert_eq!(findings.errors.len(), 1);
        assert!(matches!(
            &findings.errors[0],
            UpdateError::Lookup { name, manifest, .. }
                if name == "missing" && manifest == Path::new("/first/Cargo.toml")
        ));
        assert_eq!(
            findings.errors[0].to_string(),
            "cannot look up missing for /first/Cargo.toml"
        );
        assert_eq!(findings.projects.len(), 1);
        assert_eq!(
            findings.projects[0].updates,
            vec![update("valid", "1", "1.0.0", "1.2.0")]
        );
    }

    #[test]
    fn reports_skipped_lookups_in_one_summary_per_registry_and_reason() {
        let mut registry = FakeRegistry::default();
        registry.set_releases(Ecosystem::Rust, "up", &[("1.0.0", false)]);
        for name in ["a", "b", "c"] {
            registry.skipped.insert(
                (Ecosystem::Rust, name.to_owned()),
                ("index.crates.io", SkipReason::Unreachable),
            );
        }
        registry.skipped.insert(
            (Ecosystem::JavaScript, "d".to_owned()),
            ("registry.npmjs.org", SkipReason::RetryAfter),
        );
        let projects = vec![
            project_dependencies("/first/Cargo.toml", &[("a", "1"), ("up", "1")]),
            project_dependencies("/second/Cargo.toml", &[("b", "1"), ("c", "1")]),
            project_dependencies_for(Ecosystem::JavaScript, "/web/package.json", &[("d", "1")]),
        ];

        let findings = find_updates(&projects, &registry);

        let messages: Vec<_> = findings.errors.iter().map(ToString::to_string).collect();
        assert_eq!(
            messages,
            [
                "skipped 3 more lookups on index.crates.io because it couldn't be reached",
                "skipped 1 more lookup on registry.npmjs.org because it asked not to be sent \
                 requests yet",
            ]
        );
    }

    #[test]
    fn reports_comparison_errors_with_the_dependency_and_requirement() {
        let mut registry = FakeRegistry::default();
        registry.set_releases(Ecosystem::Rust, "broken", &[("1.0.0", false)]);
        let projects = vec![project_dependencies(
            "/project/Cargo.toml",
            &[("broken", "not-semver")],
        )];

        let findings = find_updates(&projects, &registry);

        assert!(findings.projects.is_empty(), "{:?}", findings.projects);
        assert_eq!(findings.errors.len(), 1);
        match &findings.errors[0] {
            error @ UpdateError::Compare {
                name,
                manifest,
                requirement,
                source,
            } => {
                assert_eq!(name, "broken");
                assert_eq!(manifest, Path::new("/project/Cargo.toml"));
                assert_eq!(requirement, "not-semver");
                assert_eq!(
                    error.to_string(),
                    "cannot check broken not-semver in /project/Cargo.toml"
                );
                assert_eq!(source.to_string(), "invalid version requirement");
            }
            error @ (UpdateError::Lookup { .. } | UpdateError::Skipped { .. }) => {
                panic!("expected a comparison error, got {error:?}")
            }
        }
    }
}
