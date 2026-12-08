# Control plane REST API

The local control plane exposes a minimal REST surface on
`127.0.0.1:<port>` (port selection: `--control-port` flag, then
`dashboard.port` from the manifest, then a random free port picked by
the OS). All routes that produce JSON share the shapes defined by the
`ResourceView` value type in `lightshuttle-runtime`.

## OpenAPI fragment (v0.2.0)

```yaml
openapi: 3.0.3
info:
  title: LightShuttle control plane
  version: "0.2.0"
  description: |
    Local-only HTTP API consumed by the dashboard, the `lightshuttle`
    CLI client subcommands and any operator-facing tooling. The server
    binds on `127.0.0.1` exclusively.

paths:
  /healthz:
    get:
      summary: Liveness probe
      responses:
        "200":
          description: Server is up.
          content:
            application/json:
              schema:
                type: object
                required: [status, project]
                properties:
                  status:
                    type: string
                    enum: [ok]
                  project:
                    type: string

  /api/resources:
    get:
      summary: List every managed resource
      responses:
        "200":
          description: Resource views in topological order.
          content:
            application/json:
              schema:
                type: array
                items:
                  $ref: "#/components/schemas/ResourceView"

  /api/resources/{name}:
    get:
      summary: Fetch a single resource view
      parameters:
        - in: path
          name: name
          required: true
          schema:
            type: string
      responses:
        "200":
          description: Resource view.
          content:
            application/json:
              schema:
                $ref: "#/components/schemas/ResourceView"
        "404":
          description: No resource with that name exists in the current plan.
          content:
            application/json:
              schema:
                $ref: "#/components/schemas/ApiError"

  /api/resources/{name}/restart:
    post:
      summary: Schedule a restart for one resource
      description: |
        Verifies that the resource exists, then schedules the restart
        in a detached task and returns `202` immediately. The actual
        completion is observable on `/ws/events`.
      parameters:
        - in: path
          name: name
          required: true
          schema:
            type: string
      responses:
        "202":
          description: Restart accepted and dispatched.
        "404":
          description: No resource with that name exists in the current plan.
          content:
            application/json:
              schema:
                $ref: "#/components/schemas/ApiError"
        "409":
          description: |
            Another operation holds the resource, the resource is not
            running (a stopped resource is started, not restarted), or a
            dependency of the resource is not running. The restart is then
            refused before anything is stopped, with the body
            {"error":"dependency `<dependency>` is not running","resource":"<name>"}.
          content:
            application/json:
              schema:
                $ref: "#/components/schemas/ApiError"

  /api/resources/{name}/start:
    post:
      summary: Schedule a start for one resource
      description: |
        Admits the start synchronously, then runs it in a detached task and
        returns `202` immediately. The resource starts after the stopped
        resources it depends on, each after the health of its own
        dependencies. By default the start then reaches below the resource:
        a `manual` resource brings up its stopped dependents, an `automatic`
        one brings up its stopped `automatic` dependents and leaves the
        `manual` ones stopped. The outcome is observable on `/ws/events`.
      parameters:
        - in: path
          name: name
          required: true
          schema:
            type: string
        - in: query
          name: cascade
          required: false
          schema:
            type: boolean
            default: true
          description: |
            `false` starts the resource and the dependencies it needs,
            nothing below it.
      responses:
        "202":
          description: Start accepted and dispatched.
        "404":
          description: No resource with that name exists in the current plan.
          content:
            application/json:
              schema:
                $ref: "#/components/schemas/ApiError"
        "409":
          description: |
            Another operation holds the resource or one the start needs, or
            the resource is not `stopped` or `failed`.
          content:
            application/json:
              schema:
                $ref: "#/components/schemas/ApiError"

  /api/resources/{name}/stop:
    post:
      summary: Schedule a stop for one resource
      description: |
        Admits the stop synchronously, then runs it in a detached task and
        returns `202` immediately. The running dependents of the resource
        are stopped first, in reverse dependency order, then the resource
        itself, each with a 10 second grace. No option avoids stopping the
        dependents: a dependent never runs without its dependency. The
        outcome is observable on `/ws/events`.
      parameters:
        - in: path
          name: name
          required: true
          schema:
            type: string
      responses:
        "202":
          description: Stop accepted and dispatched.
        "404":
          description: No resource with that name exists in the current plan.
          content:
            application/json:
              schema:
                $ref: "#/components/schemas/ApiError"
        "409":
          description: |
            Another operation holds the resource or one of its dependents,
            or the resource is already stopped.
          content:
            application/json:
              schema:
                $ref: "#/components/schemas/ApiError"

components:
  schemas:
    ResourceView:
      type: object
      required: [name, kind, status, healthy, image]
      properties:
        name:
          type: string
          description: Manifest-declared resource name.
        kind:
          type: string
          description: Resource kind discriminant (`postgres`, `redis`, `container`, `dockerfile`).
        status:
          $ref: "#/components/schemas/ResourceStatus"
        healthy:
          type: boolean
          description: Whether the resource passed its healthcheck.
        image:
          type: string
          description: Container image reference, as resolved at start time.
        started_at:
          type: object
          nullable: true
          description: Wall-clock time at which the runtime accepted the start request.
        last_error:
          type: string
          nullable: true
          description: Last terminal failure reason, when applicable.
        start:
          type: string
          enum: [automatic, manual]
          description: |
            When `up` starts the resource, as declared in the manifest. A
            `manual` resource is left `Stopped` by `up` until it is started
            on request.
        exit_code:
          type: integer
          nullable: true
          description: |
            Exit code of the last run that ended on its own. `null` while
            the resource has not ended, and when a signal ended it.

    ResourceStatus:
      type: string
      enum: [Pending, Starting, Running, Failed, Stopped]

    ApiError:
      type: object
      required: [error]
      properties:
        error:
          type: string
          description: Short, machine-friendly slug describing the error category.
        resource:
          type: string
          nullable: true
          description: Resource name when the error is scoped to a single resource.
```

## Status mapping reference

| `LifecycleHandleError` variant | HTTP status | `error` body slug          |
| ------------------------------ | ----------- | -------------------------- |
| `UnknownResource(name)`        | `404`       | `unknown resource`         |
| `NotSupported(op)`             | `501`       | `operation \`<op>\` is not supported yet` |
| `OperationInProgress(name)`    | `409`       | `operation already in progress` |
| `InvalidTransition { resource, status }` | `409` | `resource is <status>` |
| `DependencyNotReady { resource, dependency }` | `409` | ``dependency `<dependency>` is not running`` |
| `Runtime(_)`                   | `500`       | fixed message per kind of failure (see below) |

A `500` body never carries the text of the runtime error, which can hold host
paths, image references and daemon output. It holds one fixed message per kind
of failure, followed by `; see the lightshuttle up logs for details`. The full
error and its causes go to the server log.

| Kind of failure | Message |
| --- | --- |
| Runtime unreachable | `the container runtime is unreachable` |
| Image pull or build | `an image could not be pulled or built` |
| Start | `the resource could not be started` |
| Stop or remove | `the resource could not be stopped` |
| Resource not running | `the resource is not running` |
| Timeout | `a runtime operation timed out` |
| Log stream | `the log stream failed` |
| Anything else | `the runtime operation failed` |

A `409` body names the resource: `{"error":"operation already in
progress","resource":"<name>"}`. The message is the same whichever
operation (start, stop or restart) holds the resource or overlaps the one
requested; it replaces the former `restart already in progress`.

A restart whose dependency is stopped or failed is refused before anything is
stopped, so a running resource is never taken down for a restart that could not
bring it back. The body is
``{"error":"dependency `<dependency>` is not running","resource":"<name>"}``.

## WebSocket endpoints

### `GET /ws/logs/{name}`

Streams container logs as JSON text frames. See the `LogFrame` shape
in `lightshuttle-control/src/routes/logs_ws.rs`. Unknown resources
close with code `1003`. A runtime failure while opening the stream closes
with code `1011` and the same fixed message as a `500` body.

### Limit on open websockets

`/ws/logs/{name}` and `/ws/events` share one cap on open websockets, 64 by
default. A request over the cap is refused with `503` and the body
`{"error":"too many websocket connections"}`, before any upgrade. The slot is
freed when the socket ends. An embedder changes the cap with
`ControlState::with_websocket_limit`; a limit of zero refuses every websocket.

### `GET /ws/events`

Streams every `LifecycleEvent` emitted by the orchestrator as a JSON
text frame. The shape uses serde's internal tagging on a `type`
discriminant:

```json
{"type":"resource_started","name":"cache","container_id":"mock-cache"}
{"type":"resource_healthy","name":"cache"}
{"type":"resource_failed","name":"api","error":"timed out"}
{"type":"resource_stopped","name":"cache"}
{"type":"stack_started"}
{"type":"stack_stopping"}
{"type":"stack_stopped"}
```

The endpoint is consumed by `lightshuttle restart <resource>` to wait
for the terminal event (`resource_healthy` for the target resource,
`resource_failed` to surface a non-zero exit code). A subscriber that
falls more than 256 events behind has lost events. The server closes its
socket at the first lag with code `1013` (try again later) and the reason
`subscriber lagged; reconnect`. The client has to reconnect and resynchronise
through `GET /api/resources`.

## CLI: `lightshuttle restart`

`lightshuttle restart <resource>` reads `.lightshuttle/control.url`
from the working directory, posts to
`/api/resources/{name}/restart`, then follows `/ws/events` until the
target reports `resource_healthy` (exit `0`) or `resource_failed`
(exit `1`). `--detach` skips the follow phase and returns immediately
after the `202`. Connection failures map to exit `2`.
