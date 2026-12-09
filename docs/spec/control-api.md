# Control plane REST API

The local control plane exposes a minimal REST surface on
`127.0.0.1:<port>` (port selection: `--control-port` flag, then
`dashboard.port` from the manifest, then a random free port picked by
the OS). All routes that produce JSON share the shapes defined by the
`ResourceView` value type in `lightshuttle-runtime`.

## OpenAPI document

The REST surface, `/healthz`, `/metrics` and the two WebSocket upgrades are
described by [`control-api.openapi.json`](control-api.openapi.json), an OpenAPI
3.1 document generated from the annotations of the handlers. It cannot drift
from the router: CI fails when the committed file differs from what the code
produces. Regenerate it with:

```sh
cargo xtask openapi
```

OpenAPI cannot describe WebSocket messages, so the prose below stays the
reference for them.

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
