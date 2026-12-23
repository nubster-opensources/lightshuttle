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

## Access token

Every request carries the token of the instance, on every route including
`/healthz`, `/metrics`, the static files and the WebSocket upgrades. `up` writes
it to `.lightshuttle/<project>/token` at each start. It is accepted as:

- `Authorization: Bearer <token>`;
- the session cookie `lightshuttle_<hash>`, where `<hash>` is eight hexadecimal
  digits derived from the name of the instance.

A `GET` whose query holds a valid `token=<token>` is answered with
`303 See Other`: it sets the cookie and redirects to the same path and query
without the token. The query is never accepted in place of the header or the
cookie.

A request without a valid token gets `401 Unauthorized` with
`WWW-Authenticate: Bearer` and the body
`{"error":"missing or invalid access token"}`, or a plain text explanation when
its `Accept` header asks for `text/html`. The guard below runs first, so a
cross-origin request gets `403` whether it holds the token or not.

See the [security model](../book/src/explanation/security.md) for what the token
protects.

## Origin and Host guard

Binding to loopback does not stop a hostile web page from reaching the API, so
the control plane also checks the request headers, on every route including the
WebSocket upgrades. A request is refused with `403 Forbidden` and the plain text
body `forbidden cross-origin request` when any of the following holds:

- the `Host` header is present and is not a loopback authority (`127.0.0.1`,
  `[::1]` or `localhost`);
- `Sec-Fetch-Site` is `cross-site`;
- an `Origin` header is present and is not an `http` or `https` loopback
  authority equal to the `Host` header.

Clients that send neither `Origin` nor Fetch Metadata headers, such as the
`lightshuttle` CLI, are unaffected provided their `Host` targets loopback. The
`403` is not described in the OpenAPI document, which lists the responses of
each handler only.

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

## Shutdown

`POST /api/shutdown` asks the supervisor to tear the stack down and exit, as
Ctrl-C on `lightshuttle up` does. It answers `202` at once. The control plane
stops with the supervisor, so the end shows as a refused connection. A second
request during the teardown skips the grace that remains. An embedder accepts
these requests with `ControlState::with_shutdown`; without it the answer is
`501`.

## WebSocket endpoints

### `GET /ws/logs/{name}`

Streams the logs of a resource as JSON text frames, whatever its kind. For a
container the stream comes from the container daemon; for a native `process`
resource it comes from the bounded in-memory buffer kept by the supervisor,
which is never written to disk. See the `LogFrame` shape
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

`lightshuttle restart <resource>` reads
`.lightshuttle/<project>/control.url` and
`.lightshuttle/<project>/token` next to the manifest, posts to
`/api/resources/{name}/restart`, then follows `/ws/events` until the
target reports `resource_healthy` (exit `0`) or `resource_failed`
(exit `1`). `--detach` skips the follow phase and returns immediately
after the `202`. Connection failures map to exit `2`.
