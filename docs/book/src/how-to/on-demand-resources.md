# Start a resource on demand

Some resources are not meant to run all the time: a migration, a seed script, a
report generator, a heavy service you only need now and then. This guide shows
how to declare them so `lightshuttle up` leaves them stopped, and how to start,
stop and restart them from the dashboard or the control API.

It assumes you have booted a stack before; if not, start with the
[getting started tutorial](../tutorials/getting-started.md). For the field
grammar, see the [`container`](../reference/manifest/container.md) reference
page, and for how the lifecycle is driven, see
[The resource lifecycle](../explanation/lifecycle.md).

## Declare a resource as manual

Set `start: manual` on a `container`, `dockerfile` or `process` resource.
`postgres` and `redis` are always `automatic`.

```yaml
project:
  name: on-demand

resources:
  db:
    postgres:
      version: "16"

  migrate:
    container:
      image: alpine:3.20
      start: manual
      command: ["sh", "-c", "echo migrating && sleep 2"]
      depends_on: [db]
```

`lightshuttle up` registers `migrate` and leaves it `stopped`. The stack is
reported as started without waiting for it.

## One rule

An `automatic` resource cannot depend on a `manual` one, whether through
`depends_on` or through a `${resources.x.*}` reference. It would be started by
`up` and would need something `up` leaves stopped. Validation refuses it and
names both resources. The other direction is fine: a `manual` resource may
depend on an `automatic` one, as `migrate` does on `db` above.

## Start, stop and restart from the dashboard

The dashboard shows a `manual` badge next to the name of a manual resource, and
the buttons that its status allows:

| Status | Buttons |
| --- | --- |
| `stopped` | Start, and Start only this when a stopped dependent could come up with it |
| `failed` | Start, Stop |
| `running` | Stop, Restart |
| `pending`, `starting` | none |

The detail page follows the status on its own: the buttons and the status are
swapped in place every two seconds, and the log stream is reopened when the
resource comes up, without reloading the page.

The same operations are available through
`POST /api/resources/{name}/start`, `/stop` and `/restart`, described in the
[OpenAPI document](https://github.com/nubster-opensources/lightshuttle/blob/main/docs/spec/control-api.openapi.json)
(request, `cascade` parameter and `202`, `404` and `409` responses). The rest of
the control plane is covered by the
[control API specification](https://github.com/nubster-opensources/lightshuttle/blob/main/docs/spec/control-api.md).

## What a start and a stop bring along

- **Start** brings up the stopped dependencies of the resource first, each
  after the health of its own. Below the resource it also brings up the
  stopped dependents: all of them for a `manual` resource, only the `automatic`
  ones for an `automatic` resource.
- **Start only this** (`?cascade=false` on the API) starts the resource and the
  dependencies it needs, and nothing below it.
- **Stop** takes the running dependents down first, in reverse dependency
  order, then the resource itself, so a dependent never runs without its
  dependency.
- **Restart** acts on the resource alone. It is refused, before anything is
  stopped, when a dependency of the resource is not running: the API answers
  `409` with ``dependency `<name>` is not running``.

## When a resource ends on its own

A manual resource is often a job that finishes. Its end is followed:

- exit code `0` on a `manual` resource: it becomes `stopped`, with the code
  shown as `exit_code: 0`;
- any other code, or an end by a signal: it becomes `failed`, with the code in
  `exit_code`;
- an `automatic` resource is a service, so every end is a failure, code `0`
  included.

A stop you request yourself is never read as an end.

For a container, the exited container is kept so its logs stay readable. The
next Start removes it before creating the new one, so starting a finished job
again never collides with its name, and `lightshuttle down` removes it too,
whatever its status.

A resource that depends on a finished manual resource, and was still waiting
for it, fails naming that dependency.

## Export

A `manual` resource is exported switched off, so a deployment does not run it
by accident:

- Compose: the service carries `profiles: ["manual"]`, and is started with
  `docker compose --profile manual up`;
- Kubernetes and Helm: the workload is rendered with `replicas: 0`.

A per-resource `replicas` wins over that default. The per-target `replicas`
does not wake a `manual` resource.
