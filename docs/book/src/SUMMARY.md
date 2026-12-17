# Summary

[Introduction](introduction.md)

# Tutorials

- [Getting started](tutorials/getting-started.md)
- [The dashboard](tutorials/dashboard.md)
- [Exporting to production](tutorials/export.md)
- [Onboarding by language](tutorials/onboarding/index.md)
  - [Node.js](tutorials/onboarding/nodejs.md)
  - [Python](tutorials/onboarding/python.md)
  - [Go](tutorials/onboarding/go.md)
  - [Rust](tutorials/onboarding/rust.md)

# How-to guides

- [Overview](how-to/index.md)
- [Manage secrets and env](how-to/secrets-and-env.md)
- [Dependencies and health](how-to/dependencies-and-health.md)
- [Networking and discovery](how-to/networking-and-discovery.md)
- [Start a resource on demand](how-to/on-demand-resources.md)
- [Observability](how-to/observability.md)
- [Entrypoint and command](how-to/entrypoint-and-command.md)
- [Troubleshooting and FAQ](how-to/troubleshooting.md)

# Reference

- [Overview](reference/index.md)
- [Manifest reference](reference/manifest/index.md)
  - [project](reference/manifest/project.md)
  - [dashboard](reference/manifest/dashboard.md)
  - [observability](reference/manifest/observability.md)
  - [export](reference/manifest/export.md)
  - [postgres](reference/manifest/postgres.md)
  - [redis](reference/manifest/redis.md)
  - [container](reference/manifest/container.md)
  - [dockerfile](reference/manifest/dockerfile.md)
  - [process](reference/manifest/process.md)
  - [Common types](reference/manifest/common-types.md)
- [CLI reference](reference/cli/index.md)
  - [up](reference/cli/up.md)
  - [down](reference/cli/down.md)
  - [ps](reference/cli/ps.md)
  - [logs](reference/cli/logs.md)
  - [validate](reference/cli/validate.md)
  - [manifest](reference/cli/manifest.md)
  - [restart](reference/cli/restart.md)
  - [alias](reference/cli/alias.md)
  - [export](reference/cli/export.md)
  - [secrets](reference/cli/secrets.md)

# Explanation

- [Overview](explanation/index.md)
- [The crate architecture](explanation/architecture.md)
- [The resource lifecycle](explanation/lifecycle.md)
- [Networking and service discovery](explanation/networking.md)
- [Instances: the primary and its forks](explanation/instances.md)
- [Security model of the control plane](explanation/security.md)
