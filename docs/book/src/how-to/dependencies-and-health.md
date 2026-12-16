# Wire dependencies and gate on readiness

LightShuttle starts resources in dependency order and waits for each one
to be ready before starting the resources that need it. This guide shows
how to declare those dependencies, how readiness is decided, and how to
tighten it with a custom healthcheck.

It assumes you have booted a stack before; if not, start with the
[getting started tutorial](../tutorials/getting-started.md). For the field
grammar, see the [`container`](../reference/manifest/container.md) and
[Common types](../reference/manifest/common-types.md) reference pages.

## Declare a dependency implicitly

Most dependencies are declared for free: any `${resources.<name>.*}`
interpolation creates a dependency on `<name>`. Reading the database URL
into the application's environment is enough to make `app` start after
`db`:

```yaml
project:
  name: web-and-db

resources:
  db:
    postgres:
      version: "16"

  app:
    container:
      image: alpine:3.20
      command: ["sh", "-c", "echo connected to $DATABASE_URL && sleep 3600"]
      env:
        DATABASE_URL: ${resources.db.url}
      # Custom healthcheck: dependents wait until this command succeeds.
      healthcheck:
        test: ["CMD-SHELL", "test -f /tmp/ready"]
        interval: "1s"
        timeout: "1s"
        retries: 10
        start_period: "2s"
```

`app` will not start until `db` is healthy, and the interpolation also
gives `app` the resolved value of `DATABASE_URL` at boot.

## Declare a dependency explicitly

When you need ordering but no value flows between the resources, use
`depends_on`. It accepts a list of resource names and is available on every
resource kind:

```yaml
      depends_on:
        - db
        - cache
```

Explicit and implicit dependencies are merged and de-duplicated, so adding
`depends_on: [db]` next to a `${resources.db.url}` reference is harmless.

## Understand how readiness is decided

A resource is *ready*, and therefore unblocks its dependents, when:

- its healthcheck succeeds, if one is defined, in the manifest or by a
  `HEALTHCHECK` in the image; or
- the container reports a `running` state, if neither defines one.

A native `process` resource has no `healthcheck` field. It counts as ready
once it is running, and any exit of the process, whatever its status
code, is a failure rather than a completion: a process is meant to be a
long-running service.

The managed resource kinds (`postgres`, `redis`) ship with a built-in
healthcheck, so a dependent waits for a real connection, not just a started
process. Independent resources start in parallel; only dependency edges
force serialisation.

## Add a custom healthcheck

For a plain `container`, "running" is often too weak: the process is up but
not yet serving. Add a `healthcheck` so dependents wait for genuine
readiness. The fields mirror Docker Compose:

```yaml
      healthcheck:
        test: ["CMD-SHELL", "curl -fsS http://localhost:8080/health || exit 1"]
        interval: "5s"
        timeout: "3s"
        retries: 5
        start_period: "5s"
```

- `test` is required; its first element should be `CMD` (exec form) or
  `CMD-SHELL` (run through a shell).
- `interval`, `timeout` and `start_period` are Go duration strings
  (`"5s"`, `"500ms"`, `"2m"`); they default to `5s`, `3s` and `5s`.
- `retries` is the number of consecutive failures before the resource is
  marked unhealthy; it defaults to `5`.
- `start_period` is a grace window after start during which failures are
  not counted, so a slow boot does not trip the check.

## Override the healthcheck of an image

Some images ship their own `HEALTHCHECK`. LightShuttle waits for it as it
does for one you declare, for up to 60 seconds, then fails the resource. If
that probe is slow, or checks something your setup does not provide, declare
a `healthcheck` on the resource: it replaces the one of the image and sets
its own time budget. To be ready as soon as the container runs, turn the
probe off:

```yaml
      healthcheck:
        test: ["NONE"]
```

`NONE` applies to `lightshuttle up` and to the Compose export. The
Kubernetes and Helm exports do not recognise it: declare a real probe on a
resource you export to them.

## Let `validate` catch wiring mistakes

`lightshuttle validate` checks the dependency graph without touching
Docker. These mistakes are hard errors at validate time:

- a dependency on a resource that does not exist;
- a dependency cycle, with every resource in the cycle named in the
  message;
- an automatic resource that depends, directly or through a
  `${resources.<name>.*}` reference, on a `start: manual` resource
  (`AutomaticDependsOnManual`);
- a reference to `host` or `port` of a `process` that declares no `port`
  (`ProcessReferenceWithoutPort`);
- a reference to `url` of a `process`, which has none
  (`ProcessUrlReference`); and
- a `process` that depends on a container or Dockerfile resource
  publishing no port (`ProcessDependencyWithoutPublishedPort`).

Run it in CI to fail the build on any of them:

```sh
$ lightshuttle validate
```

The `--strict` flag is accepted but has no extra effect today: the parser
already refuses everything that could have been a warning.

Shutdown follows the reverse order: dependents stop before the resources
they relied on.

For the reasoning behind this ordering, readiness gating and the shutdown grace
window, see [The resource lifecycle](../explanation/lifecycle.md).
