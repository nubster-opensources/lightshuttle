//! Top-level parse and serialise entry points on [`Manifest`].
//!
//! This module contains the `impl Manifest` blocks for [`Manifest::parse`]
//! and [`Manifest::to_yaml`], kept separate from the struct definition so
//! that the model module stays free of `serde_norway` coupling.

use crate::error::{ManifestError, Result};
use crate::host_port::assign_host_ports;
use crate::model::Manifest;

impl Manifest {
    /// Parse a `lightshuttle.yml` manifest from a YAML string.
    ///
    /// Three phases run in sequence:
    ///
    /// 1. Structural decoding via `serde_norway`. Unknown fields cause an
    ///    error (`deny_unknown_fields` is set on every model type).
    /// 2. Semantic validation via [`Manifest::validate`]: naming rules,
    ///    dependency cycle detection, reference resolution and host port
    ///    conflicts.
    /// 3. Host port allocation: every `postgres` or `redis` resource without
    ///    a `port` receives the first free host port from its default (5432
    ///    or 6379), in declaration order, skipping every port declared
    ///    explicitly. The parsed manifest therefore always carries a `port`
    ///    for them.
    ///
    /// Returns the first [`ManifestError`] encountered, or the fully
    /// validated manifest.
    ///
    /// ```rust,no_run
    /// use lightshuttle_manifest::Manifest;
    ///
    /// let yaml = r#"
    /// project:
    ///   name: demo
    /// resources:
    ///   db:
    ///     postgres:
    ///       version: "16"
    /// "#;
    ///
    /// let manifest = Manifest::parse(yaml).expect("valid manifest");
    /// assert_eq!(manifest.project.name, "demo");
    /// ```
    pub fn parse(yaml: &str) -> Result<Self> {
        let mut manifest: Self = serde_norway::from_str(yaml).map_err(ManifestError::from)?;
        manifest.validate()?;
        assign_host_ports(&mut manifest);
        Ok(manifest)
    }

    /// Serialise the manifest back to a YAML string.
    ///
    /// Optional fields with a `None` value and empty collections are omitted
    /// from the output. The serialisation is lossless for the v0 model: a
    /// round-trip through `parse` then `to_yaml` then `parse` produces an
    /// equal [`Manifest`].
    ///
    /// ```rust,no_run
    /// use lightshuttle_manifest::Manifest;
    ///
    /// let yaml = "project:\n  name: demo\nresources: {}\n";
    /// let manifest = Manifest::parse(yaml).unwrap();
    /// let output = manifest.to_yaml().unwrap();
    /// assert!(output.contains("name: demo"));
    /// ```
    pub fn to_yaml(&self) -> Result<String> {
        serde_norway::to_string(self).map_err(ManifestError::from)
    }
}
