//! Semantic validation: naming rules, dependency graph, references.
//!
//! This module provides the [`Manifest::validate`] method. All validation
//! passes are private functions called from that single entry point. The
//! passes run in dependency order:
//!
//! 1. Name pattern check for the project name and every resource name.
//! 2. Kind-specific checks (required fields, database name pattern,
//!    healthcheck duration syntax).
//! 3. Literal checks (a `container` or `dockerfile` volume mapping, or a
//!    `process` `working_dir`, containing `${` is refused: they are never
//!    interpolated).
//! 4. Dependency graph check (unknown references, cycle detection via
//!    depth-first search with three-colour marking).
//! 5. Interpolation reference check (unknown `${resources.name.property}`
//!    targets).
//! 6. Dashboard port check (rejects port `0`).
//! 7. Host port check (two resources must not publish the same host port).
//! 8. Export target check (resource keys in export sub-tables must exist
//!    in the manifest).

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;

use crate::error::{ManifestError, Result};
use crate::host_port::declared_host_ports;
use crate::interpolate::{InterpolationContext, Interpolator, Reference};
use crate::model::{Command, Healthcheck, Manifest, ResourceKind, StartMode};

const NAME_PATTERN: &str = "^[a-z][a-z0-9_-]{0,31}$";
const DATABASE_PATTERN: &str = "^[a-z][a-z0-9_]{0,62}$";
const NAME_MAX_LEN: usize = 32;
/// PostgreSQL truncates identifiers at 63 bytes, so a longer database
/// name would be silently shortened at runtime.
const DATABASE_MAX_LEN: usize = 63;

impl Manifest {
    /// Run semantic validation on the manifest.
    ///
    /// Called automatically by [`Manifest::parse`] after structural
    /// decoding. Can also be called manually when a [`Manifest`] is built
    /// programmatically rather than parsed from YAML.
    ///
    /// The following checks are performed in order:
    ///
    /// - Project name and every resource name match `^[a-z][a-z0-9_-]{0,31}$`.
    /// - Kind-specific constraints: non-empty `image` for `container`,
    ///   non-empty `context` for `dockerfile`, valid `database` pattern for
    ///   `postgres`, non-empty `command` for `process`, syntactically valid
    ///   healthcheck durations for all kinds.
    /// - No `container` or `dockerfile` volume mapping contains `${`: volumes
    ///   are taken literally and never interpolated.
    /// - No `process` `working_dir` contains `${`: it is taken literally too.
    /// - No cycles in the `depends_on` graph.
    /// - No `process` depends on a container that publishes no port.
    /// - All `${resources.name.*}` interpolations reference existing resources,
    ///   none asks `url` of a `process`, and none asks an address (`host` or
    ///   `port`) of a `process` that declares no `port`.
    /// - `dashboard.port` is not `0`.
    /// - No two resources declare the same host port (managed `port`, container
    ///   or dockerfile host port, process `port`, explicit dashboard port).
    /// - All resource keys inside `export.*.resources` exist in the manifest.
    ///
    /// Returns the first [`ManifestError`] encountered, or `Ok(())`.
    pub fn validate(&self) -> Result<()> {
        validate_name(&self.project.name)?;

        for (name, kind) in &self.resources {
            validate_name(name)?;
            validate_resource_kind(name, kind)?;
        }

        check_volumes_are_literal(self)?;
        check_working_dir_is_literal(self)?;
        validate_dependency_graph(&self.resources)?;
        validate_automatic_does_not_depend_on_manual(self)?;
        validate_process_dependencies(&self.resources)?;
        validate_references(self)?;
        validate_dashboard(self)?;
        validate_host_ports_are_distinct(self)?;
        validate_export_targets(self)?;
        Ok(())
    }
}

/// Refuse any `container` or `dockerfile` volume mapping containing `${`.
///
/// Volumes are taken literally and never interpolated. The `..` traversal
/// guard of `resolve_host_paths` (#118) runs before interpolation, so a value
/// resolved afterwards from `${env.*}` would bypass it. The escaped `${{`
/// form is refused too: a volume never reaches the interpolator, so the
/// escape has no meaning there. The first offending mapping, in manifest
/// order, is reported.
fn check_volumes_are_literal(manifest: &Manifest) -> Result<()> {
    for (name, kind) in &manifest.resources {
        let volumes = match kind {
            ResourceKind::Container(container) => &container.volumes,
            ResourceKind::Dockerfile(dockerfile) => &dockerfile.volumes,
            // Listed rather than matched with `_`, so a future kind that
            // carries volume mappings cannot be skipped by omission.
            ResourceKind::Postgres(_) | ResourceKind::Redis(_) | ResourceKind::Process(_) => {
                continue;
            }
        };
        if let Some(mapping) = volumes.iter().find(|mapping| mapping.contains("${")) {
            return Err(ManifestError::InterpolatedVolume {
                resource: name.clone(),
                mapping: mapping.clone(),
            });
        }
    }
    Ok(())
}

/// Refuse any `process` `working_dir` containing `${`.
///
/// A process working directory is a host path, anchored on the manifest
/// directory and checked for `..` by `resolve_host_paths` before interpolation
/// runs, so a value resolved afterwards would bypass that check. The escaped
/// `${{` form is refused too: the value never reaches the interpolator. The
/// first offending process, in manifest order, is reported.
fn check_working_dir_is_literal(manifest: &Manifest) -> Result<()> {
    for (name, kind) in &manifest.resources {
        let ResourceKind::Process(process) = kind else {
            continue;
        };
        if let Some(working_dir) = process
            .working_dir
            .as_ref()
            .filter(|working_dir| working_dir.contains("${"))
        {
            return Err(ManifestError::InterpolatedWorkingDir {
                resource: name.clone(),
                working_dir: working_dir.clone(),
            });
        }
    }
    Ok(())
}

/// Refuse an automatic resource that depends, directly or through a
/// `${resources.x.*}` reference, on a manual one.
///
/// Only direct edges of the merged graph are checked: any chain from an
/// automatic resource down to a manual one contains a direct
/// automatic-to-manual edge, which is the one named in the error.
fn validate_automatic_does_not_depend_on_manual(manifest: &Manifest) -> Result<()> {
    for (name, kind) in &manifest.resources {
        if kind.start_mode() != StartMode::Automatic {
            continue;
        }
        for dependency in kind.merged_dependencies(name) {
            let is_manual = manifest
                .resources
                .get(dependency.as_str())
                .is_some_and(|target| target.start_mode() == StartMode::Manual);
            if is_manual {
                return Err(ManifestError::AutomaticDependsOnManual {
                    resource: name.clone(),
                    dependency,
                });
            }
        }
    }
    Ok(())
}

fn validate_export_targets(manifest: &Manifest) -> Result<()> {
    let Some(export) = &manifest.export else {
        return Ok(());
    };
    let known: HashSet<&str> = manifest.resources.keys().map(String::as_str).collect();

    let mut overrides: Vec<(&str, &String)> = Vec::new();
    if let Some(compose) = &export.compose {
        overrides.extend(compose.resources.keys().map(|n| ("export.compose", n)));
    }
    if let Some(kubernetes) = &export.kubernetes {
        overrides.extend(
            kubernetes
                .resources
                .keys()
                .map(|n| ("export.kubernetes", n)),
        );
    }
    if let Some(helm) = &export.helm {
        overrides.extend(helm.resources.keys().map(|n| ("export.helm", n)));
    }

    for (target, name) in overrides {
        if !known.contains(name.as_str()) {
            return Err(ManifestError::UnknownResource(format!(
                "`{name}` (referenced from `{target}.resources`)"
            )));
        }
    }

    Ok(())
}

fn validate_dashboard(manifest: &Manifest) -> Result<()> {
    if let Some(dashboard) = &manifest.dashboard
        && let Some(port) = dashboard.port
        && port == 0
    {
        return Err(ManifestError::InvalidDashboardPort { port });
    }
    Ok(())
}

fn validate_host_ports_are_distinct(manifest: &Manifest) -> Result<()> {
    let mut seen: HashMap<u16, &str> = HashMap::new();
    for (port, owner) in declared_host_ports(manifest) {
        match seen.get(&port) {
            Some(&first) if first != owner => {
                return Err(ManifestError::DuplicateHostPort {
                    port,
                    first: first.to_owned(),
                    second: owner.to_owned(),
                });
            }
            Some(_) => {}
            None => {
                seen.insert(port, owner);
            }
        }
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<()> {
    if matches_name_pattern(name) {
        Ok(())
    } else {
        Err(ManifestError::InvalidName {
            name: name.to_owned(),
            pattern: NAME_PATTERN,
        })
    }
}

fn matches_name_pattern(name: &str) -> bool {
    if name.is_empty() || name.len() > NAME_MAX_LEN {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap_or(' ');
    if !first.is_ascii_lowercase() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn matches_database_pattern(name: &str) -> bool {
    if name.is_empty() || name.len() > DATABASE_MAX_LEN {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap_or(' ');
    if !first.is_ascii_lowercase() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn validate_resource_kind(name: &str, kind: &ResourceKind) -> Result<()> {
    match kind {
        ResourceKind::Postgres(c) => {
            if let Some(db) = c.database.as_deref()
                && !matches_database_pattern(db)
            {
                return Err(ManifestError::InvalidName {
                    name: db.to_owned(),
                    pattern: DATABASE_PATTERN,
                });
            }
        }
        ResourceKind::Container(c) => {
            if c.image.trim().is_empty() {
                return Err(ManifestError::MissingField {
                    resource: name.to_owned(),
                    field: "image",
                });
            }
            validate_entrypoint(name, c.entrypoint.as_ref())?;
            validate_entrypoint_with_command(name, c.entrypoint.as_ref(), c.command.as_ref())?;
            validate_secret_keys(name, &c.env, &c.secrets)?;
        }
        ResourceKind::Dockerfile(c) => {
            if c.context.trim().is_empty() {
                return Err(ManifestError::MissingField {
                    resource: name.to_owned(),
                    field: "context",
                });
            }
            validate_entrypoint(name, c.entrypoint.as_ref())?;
            validate_entrypoint_with_command(name, c.entrypoint.as_ref(), c.command.as_ref())?;
            validate_secret_keys(name, &c.env, &c.secrets)?;
        }
        ResourceKind::Redis(_) => {}
        ResourceKind::Process(c) => {
            if c.command.is_empty() {
                return Err(ManifestError::EmptyProcessCommand {
                    resource: name.to_owned(),
                });
            }
        }
    }

    if let Some(hc) = kind.healthcheck() {
        validate_healthcheck(hc)?;
    }

    Ok(())
}

fn validate_secret_keys(
    resource: &str,
    env: &indexmap::IndexMap<String, String>,
    secrets: &indexmap::IndexMap<String, String>,
) -> Result<()> {
    if let Some(key) = secrets.keys().find(|key| env.contains_key(*key)) {
        return Err(ManifestError::DuplicateEnvironmentKey {
            resource: resource.to_owned(),
            key: key.clone(),
        });
    }
    Ok(())
}

/// Rejects `entrypoint: []` and an empty (or whitespace-only) `entrypoint: ""`.
///
/// An empty list form, spelled `entrypoint: []` in Compose, is refused at
/// the door: it resolves to a container with no command at all. A blank
/// string form is rejected under the same error: it resolves to
/// `["sh", "-c", ""]`, a container that exits instantly. The Docker Engine
/// API's own reset spelling, `entrypoint: [""]`, is a one-element list, not
/// an empty one, so it is not caught here and passes through unchanged.
/// Whether that spelling should also be refused is out of scope for v0
/// (locked design decision, left unarbitrated on purpose).
fn validate_entrypoint(name: &str, entrypoint: Option<&Command>) -> Result<()> {
    let is_empty = match entrypoint {
        Some(Command::Args(args)) => args.is_empty(),
        Some(Command::Single(s)) => s.trim().is_empty(),
        None => false,
    };
    if is_empty {
        return Err(ManifestError::EmptyEntrypoint {
            resource: name.to_owned(),
        });
    }
    Ok(())
}

/// Rejects a string `entrypoint` combined with a non-empty `command`.
///
/// A string entrypoint resolves to `["sh", "-c", "<entrypoint>"]`. The
/// `command` is appended after it, and under `sh -c` the first extra
/// argument binds to `$0` while the rest become positional parameters, so
/// the `command` never reaches the entrypoint script: it is dropped without
/// any error. This holds whatever the form of the `command`, a string
/// included, because a string `command` resolves to `["sh", "-c", ...]`
/// and is appended in the same way. The list form of the entrypoint
/// (exec form) has no such wrapper and is always accepted. An empty
/// `command` list is dropped when the spec is resolved, so it is accepted
/// as well.
fn validate_entrypoint_with_command(
    name: &str,
    entrypoint: Option<&Command>,
    command: Option<&Command>,
) -> Result<()> {
    let has_command = match command {
        Some(Command::Args(args)) => !args.is_empty(),
        Some(Command::Single(_)) => true,
        None => false,
    };
    if matches!(entrypoint, Some(Command::Single(_))) && has_command {
        return Err(ManifestError::EntrypointStringWithCommand {
            resource: name.to_owned(),
        });
    }
    Ok(())
}

fn validate_healthcheck(hc: &Healthcheck) -> Result<()> {
    if hc.test.is_empty() {
        return Err(ManifestError::InvalidInterpolation(
            "healthcheck.test cannot be empty".to_owned(),
        ));
    }
    parse_duration(&hc.interval)?;
    parse_duration(&hc.timeout)?;
    parse_duration(&hc.start_period)?;
    Ok(())
}

/// Checks a duration against the single grammar of the project.
///
/// Validation used to have its own, looser reading of a duration: a run of
/// digits and dots followed by a unit. `.s` and `1..2s` matched that and are
/// not numbers, so a manifest could pass `validate` and fail at `up`. Both
/// stages now go through [`crate::canonical::parse_duration`], which is what
/// makes the promise of `validate` true by construction rather than by
/// coincidence.
fn parse_duration(input: &str) -> Result<()> {
    crate::canonical::parse_duration(input)
        .map(|_| ())
        .map_err(|_| ManifestError::InvalidDuration(input.to_owned()))
}

fn validate_dependency_graph(resources: &IndexMap<String, ResourceKind>) -> Result<()> {
    for (resource, kind) in resources {
        for dep in kind.depends_on() {
            if !resources.contains_key(dep) {
                return Err(ManifestError::UnknownResource(format!(
                    "`{dep}` (depended on by `{resource}`)"
                )));
            }
        }
    }

    let graph: HashMap<&str, Vec<&str>> = resources
        .iter()
        .map(|(name, kind)| {
            let deps: Vec<&str> = kind
                .merged_dependencies(name)
                .into_iter()
                .filter_map(|dep| {
                    resources
                        .get_key_value(dep.as_str())
                        .map(|(k, _)| k.as_str())
                })
                .collect();
            (name.as_str(), deps)
        })
        .collect();

    let mut colors: HashMap<&str, Color> = graph.keys().map(|n| (*n, Color::White)).collect();
    let nodes: Vec<&str> = graph.keys().copied().collect();
    for node in nodes {
        let mut stack: Vec<&str> = Vec::new();
        visit(node, &graph, &mut colors, &mut stack)?;
    }

    Ok(())
}

#[derive(Clone, Copy)]
enum Color {
    White,
    Gray,
    Black,
}

fn visit<'a>(
    node: &'a str,
    graph: &HashMap<&'a str, Vec<&'a str>>,
    colors: &mut HashMap<&'a str, Color>,
    stack: &mut Vec<&'a str>,
) -> Result<()> {
    match colors.get(node) {
        Some(Color::Black) => return Ok(()),
        Some(Color::Gray) => {
            let start = stack.iter().position(|n| *n == node).unwrap_or(0);
            let mut cycle: Vec<&str> = stack[start..].to_vec();
            cycle.push(node);
            return Err(ManifestError::Cycle(cycle.join(" -> ")));
        }
        _ => {}
    }
    colors.insert(node, Color::Gray);
    stack.push(node);

    let deps: Vec<&str> = graph.get(node).cloned().unwrap_or_default();
    for dep in deps {
        visit(dep, graph, colors, stack)?;
    }

    stack.pop();
    colors.insert(node, Color::Black);
    Ok(())
}

/// Properties of a resource whose value is an address, and which therefore
/// cannot be rendered for a `process` that declares no `port`.
///
/// Listed rather than treated as "any property" so that a property added
/// later gets a deliberate decision instead of silently inheriting this
/// refusal. `url` is absent on purpose: a process never exposes one, and
/// [`ManifestError::ProcessUrlReference`] refuses it first, with or without a
/// `port`. Today a portless process exposes none of the two, so the list
/// happens to cover everything else a reference could ask of it.
const ADDRESS_PROPERTIES: [&str; 2] = ["host", "port"];

fn validate_references(manifest: &Manifest) -> Result<()> {
    let ctx = InterpolationContext::new();
    let interpolator = Interpolator::new(&ctx);
    let known_resources: HashSet<&str> = manifest.resources.keys().map(String::as_str).collect();

    for (name, kind) in &manifest.resources {
        for value in kind.interpolatable_strings() {
            for reference in interpolator.scan(&value)? {
                let Reference::Resource {
                    name: target,
                    property,
                } = reference
                else {
                    continue;
                };
                if !known_resources.contains(target.as_str()) {
                    return Err(ManifestError::UnknownResource(format!(
                        "`{target}` (referenced from `{name}`)"
                    )));
                }
                if property == "url"
                    && matches!(
                        manifest.resources.get(target.as_str()),
                        Some(ResourceKind::Process(_))
                    )
                {
                    return Err(ManifestError::ProcessUrlReference {
                        consumer: name.clone(),
                        target,
                    });
                }
                if is_portless_process(manifest, &target)
                    && ADDRESS_PROPERTIES.contains(&property.as_str())
                {
                    return Err(ManifestError::ProcessReferenceWithoutPort {
                        consumer: name.clone(),
                        target,
                        property,
                    });
                }
            }
        }
    }

    Ok(())
}

/// Whether `name` designates a `process` resource that declares no `port`.
fn is_portless_process(manifest: &Manifest, name: &str) -> bool {
    matches!(
        manifest.resources.get(name),
        Some(ResourceKind::Process(c)) if c.port.is_none()
    )
}

/// Refuse a `process` that depends on a container publishing no port.
///
/// A process reaches a container through a port published on the host
/// loopback, never through the project network: it is not attached to it.
/// A container that publishes nothing therefore offers the process no address
/// at all, so the dependency could only ever be a wait for something
/// unreachable.
///
/// Only `container` and `dockerfile` can publish nothing. `postgres` and
/// `redis` always publish, on their declared port or on the default for the
/// engine, and another `process` is covered by
/// [`ManifestError::ProcessReferenceWithoutPort`] instead.
fn validate_process_dependencies(resources: &IndexMap<String, ResourceKind>) -> Result<()> {
    for (name, kind) in resources {
        if !matches!(kind, ResourceKind::Process(_)) {
            continue;
        }
        for dependency in kind.depends_on() {
            let published_ports = match resources.get(dependency) {
                Some(ResourceKind::Container(c)) => &c.ports,
                Some(ResourceKind::Dockerfile(c)) => &c.ports,
                _ => continue,
            };
            if published_ports.is_empty() {
                return Err(ManifestError::ProcessDependencyWithoutPublishedPort {
                    process: name.clone(),
                    container: dependency.clone(),
                });
            }
        }
    }

    Ok(())
}
