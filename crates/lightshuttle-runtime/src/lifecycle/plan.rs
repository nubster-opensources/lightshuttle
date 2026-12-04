//! Resolved execution plan: topologically sorted nodes plus the dependency graph.
//!
//! The entry point is [`LifecyclePlan::from_manifest`], which converts a
//! parsed [`lightshuttle_manifest::Manifest`] into a [`LifecyclePlan`]. The
//! conversion resolves every resource to a [`lightshuttle_spec::ContainerSpec`]
//! and sorts the nodes using Kahn's topological sort algorithm. The resulting
//! order guarantees that a resource is always listed after all of its
//! dependencies, which allows the [`crate::LifecycleManager`] to start
//! independent branches in parallel.

use std::collections::{HashMap, HashSet};

use lightshuttle_manifest::{Manifest, ResourceKind, StartMode};

use crate::lifecycle::error::LifecycleError;
use lightshuttle_spec::image_label;

/// A single resource to manage, kept in its pre-lowering manifest form.
///
/// The plan is built without lowering to a `ContainerSpec`: an interpolatable
/// field such as a volume mapping cannot be canonically parsed while it still
/// holds a `${...}` expression. The runtime resolves every interpolatable
/// field and lowers the resource to a `ContainerSpec` only at start time, so a
/// single canonical field walk drives both scanning and substitution without
/// drift (#276).
#[derive(Debug, Clone)]
pub struct PlanNode {
    /// Resource name as declared in the manifest.
    pub name: String,
    /// Resource kind discriminant (`postgres`, `redis`, `container`,
    /// `dockerfile`), mirrored from the manifest.
    pub kind: String,
    /// Project name as declared in the manifest, needed to lower the resource
    /// and to derive the container name and project label.
    pub project: String,
    /// Display image reference, derived without lowering. May still hold an
    /// unresolved `${...}` expression for a `container` whose image is
    /// interpolated; it is shown as-is until the resource starts.
    pub image_label: String,
    /// Raw manifest resource, resolved and lowered to a `ContainerSpec` at
    /// start time.
    pub resource: ResourceKind,
    /// Names of resources this one depends on.
    pub depends_on: Vec<String>,
    /// When `up` starts this resource, mirrored from the manifest.
    pub start_mode: StartMode,
}

impl PlanNode {
    /// Container name, following the `<project>_<resource>` convention that
    /// [`lightshuttle_spec::from_resource`] uses when it lowers the resource.
    #[must_use]
    pub fn container_name(&self) -> String {
        format!("{}_{}", self.project, self.name)
    }
}

/// Topologically sorted execution plan.
///
/// Built by [`LifecyclePlan::from_manifest`] and consumed by
/// [`crate::LifecycleManager`]. The node order guarantees that every resource
/// appears after all of its direct and transitive dependencies.
///
/// # Example
///
/// ```rust,no_run
/// use lightshuttle_manifest::Manifest;
/// use lightshuttle_runtime::LifecyclePlan;
///
/// # fn example() -> Result<(), lightshuttle_runtime::LifecycleError> {
/// let yaml = r#"
/// project:
///   name: myapp
/// resources:
///   db:
///     postgres:
///       version: "16"
///   api:
///     container:
///       image: myapp:latest
///       depends_on: [db]
/// "#;
///
/// let manifest = Manifest::parse(yaml).expect("valid manifest");
/// let plan = LifecyclePlan::from_manifest(&manifest)?;
///
/// // Nodes are sorted: "db" appears before "api".
/// for node in plan.nodes() {
///     println!("{} ({}) -> {:?}", node.name, node.kind, node.depends_on);
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct LifecyclePlan {
    nodes: Vec<PlanNode>,
    edges: HashMap<String, Vec<String>>,
}

impl LifecyclePlan {
    /// Build a plan from a parsed manifest.
    ///
    /// Resolves the dependency graph and performs a topological sort (Kahn's
    /// algorithm). Resources are kept in their raw manifest form; lowering to a
    /// `ContainerSpec` happens at start time, after interpolation, so a field
    /// that still holds a `${...}` expression is never parsed here.
    ///
    /// # Errors
    ///
    /// Returns [`crate::LifecycleError::Cycle`] when the dependency graph
    /// contains a cycle, and [`crate::LifecycleError::ResourceNotFound`] when a
    /// resource references an unknown dependency. Spec-build failures (an
    /// invalid image reference, port or volume mapping) surface when the
    /// resource is started, not here.
    pub fn from_manifest(manifest: &Manifest) -> Result<Self, LifecycleError> {
        let project = manifest.project.name.as_str();

        // Build edges and retain the raw resources. Lowering to a
        // `ContainerSpec` is deferred to start time (after interpolation), so
        // the plan never parses a field that may still hold a `${...}`
        // expression.
        let mut deps: HashMap<String, Vec<String>> = HashMap::new();
        let mut kinds: HashMap<String, &'static str> = HashMap::new();
        let mut raw_resources: HashMap<String, ResourceKind> = HashMap::new();
        let mut image_labels: HashMap<String, String> = HashMap::new();
        for (name, kind) in &manifest.resources {
            deps.insert(name.clone(), kind.merged_dependencies(name));
            kinds.insert(name.clone(), kind.kind_name());
            image_labels.insert(name.clone(), image_label(project, name, kind));
            raw_resources.insert(name.clone(), kind.clone());
        }

        // Verify every dependency points to an existing resource.
        for (name, dependencies) in &deps {
            for dependency in dependencies {
                if !raw_resources.contains_key(dependency) {
                    return Err(LifecycleError::ResourceNotFound(format!(
                        "`{dependency}` (depended on by `{name}`)"
                    )));
                }
            }
        }

        // Kahn's algorithm for topological sort.
        // Build reverse adjacency: dependency → resources that depend on it.
        let mut reverse: HashMap<String, Vec<String>> = HashMap::new();
        for (name, dependencies) in &deps {
            for dependency in dependencies {
                reverse
                    .entry(dependency.clone())
                    .or_default()
                    .push(name.clone());
            }
        }

        // Start with nodes that no one depends on (in_degree == 0 in the
        // reverse graph means "no dependent waits on this one"). For a
        // dependency edge dep → res, res is added to nodes that depend
        // on dep; topo order should yield deps first.
        //
        // We invert: deps come before their dependents.
        // in_degree counts how many incoming dependency edges (= how
        // many of my own dependencies) each node has.
        let mut in_count: HashMap<String, usize> = raw_resources
            .keys()
            .map(|name| (name.clone(), deps.get(name).map_or(0, Vec::len)))
            .collect();

        let mut ready: Vec<String> = in_count
            .iter()
            .filter(|(_, count)| **count == 0)
            .map(|(name, _)| name.clone())
            .collect();
        // Deterministic order: sort by name.
        ready.sort();

        let mut sorted: Vec<String> = Vec::with_capacity(raw_resources.len());
        while let Some(node) = ready.pop() {
            sorted.push(node.clone());
            if let Some(dependents) = reverse.get(&node) {
                let mut newly_ready: Vec<String> = Vec::new();
                for dependent in dependents {
                    let count = in_count.get_mut(dependent).expect("dependent indexed");
                    *count -= 1;
                    if *count == 0 {
                        newly_ready.push(dependent.clone());
                    }
                }
                newly_ready.sort();
                ready.extend(newly_ready);
            }
        }

        if sorted.len() != raw_resources.len() {
            let unresolved: Vec<&String> = raw_resources
                .keys()
                .filter(|name| !sorted.contains(name))
                .collect();
            return Err(LifecycleError::Cycle(format!(
                "{unresolved:?} involved in a cycle"
            )));
        }

        // Snapshot the edges before draining deps into the nodes.
        let edges = deps.clone();

        let nodes: Vec<PlanNode> = sorted
            .into_iter()
            .map(|name| {
                let dependencies = deps.remove(&name).unwrap_or_default();
                let kind = kinds
                    .remove(&name)
                    .expect("kind indexed by name")
                    .to_owned();
                let resource = raw_resources
                    .remove(&name)
                    .expect("raw resource indexed by name");
                let image_label = image_labels
                    .remove(&name)
                    .expect("image label indexed by name");
                PlanNode {
                    name,
                    kind,
                    project: project.to_owned(),
                    image_label,
                    start_mode: resource.start_mode(),
                    resource,
                    depends_on: dependencies,
                }
            })
            .collect();

        Ok(Self { nodes, edges })
    }

    /// Returns the nodes in topological order.
    ///
    /// A node is guaranteed to appear after every node it depends on.
    /// The [`crate::LifecycleManager`] iterates this slice to start resources
    /// in order, spawning independent branches concurrently.
    #[must_use]
    pub fn nodes(&self) -> &[PlanNode] {
        &self.nodes
    }

    /// Returns the names of resources that directly depend on `name`,
    /// sorted alphabetically.
    ///
    /// Used during teardown to determine which downstream resources must be
    /// stopped before their dependency can be removed.
    #[must_use]
    pub fn dependents_of(&self, name: &str) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for (resource, deps) in &self.edges {
            if deps.iter().any(|d| d == name) {
                out.push(resource.as_str());
            }
        }
        out.sort_unstable();
        out
    }

    /// Transitive dependencies of `name`, in topological order.
    ///
    /// The result never contains `name` itself. A dependency always precedes
    /// the resources that need it.
    #[must_use]
    pub fn dependencies_closure(&self, name: &str) -> Vec<&str> {
        let reached = Self::reach(name, |resource| {
            self.edges
                .get(resource)
                .map(|dependencies| dependencies.iter().map(String::as_str).collect())
                .unwrap_or_default()
        });
        self.in_topological_order(&reached)
    }

    /// Transitive dependents of `name`, in topological order.
    ///
    /// The result never contains `name` itself. A dependent always follows
    /// the resources it needs.
    #[must_use]
    pub fn dependents_closure(&self, name: &str) -> Vec<&str> {
        let reached = Self::reach(name, |resource| self.dependents_of(resource));
        self.in_topological_order(&reached)
    }

    /// Every resource reachable from `start` by repeatedly following
    /// `neighbours`, `start` itself excluded.
    fn reach<'plan>(
        start: &str,
        neighbours: impl Fn(&str) -> Vec<&'plan str>,
    ) -> HashSet<&'plan str> {
        let mut reached: HashSet<&str> = HashSet::new();
        let mut pending: Vec<&str> = neighbours(start);
        while let Some(resource) = pending.pop() {
            if resource != start && reached.insert(resource) {
                pending.extend(neighbours(resource));
            }
        }
        reached
    }

    /// The members of `selected`, in the plan's topological order.
    fn in_topological_order(&self, selected: &HashSet<&str>) -> Vec<&str> {
        self.nodes
            .iter()
            .map(|node| node.name.as_str())
            .filter(|name| selected.contains(name))
            .collect()
    }
}
