# Security model of the control plane

`lightshuttle up` starts a control plane next to your stack. It serves the
dashboard, the REST API, `/metrics` and two websockets. This page says what that
control plane assumes, what it protects against, and what it does not.

## A single-user workstation

The control plane listens on the loopback address only, on a port chosen at
startup: `--control-port` if you pass it, else `dashboard.port` from the
manifest, else a free port picked by the operating system. It has no authentication and no CSRF token. A request that reaches the
port is trusted.

That is acceptable for one reason: LightShuttle is a development orchestrator
that runs on your own machine. The person who can reach `127.0.0.1` is you. An
account system would add friction for the only user and protect nothing from
anyone else who can already run `docker` as you.

The control plane can restart, stop and start the resources of your stack. It
cannot run arbitrary commands, and it does not edit the manifest.

## What still protects you

Loopback does not stop a web page you visit from sending requests to
`localhost`. Three checks cover that case, in `routes/mod.rs`:

- The `Host` header must name a loopback address. This blocks DNS rebinding.
  A request that carries no `Host` header at all (an in-process or HTTP/2
  client; browsers always send one) is not refused on that ground.
- A request marked `Sec-Fetch-Site: cross-site` is refused.
- An `Origin` header, when present, must be a loopback address that matches the
  `Host` header.

Clients that are not browsers, such as the `lightshuttle` CLI, send none of the
browser headers and keep working.

Every response also carries these headers:

- A content security policy with `script-src 'self'`. The dashboard has no
  inline script, so an injected one does not run.
- `X-Frame-Options: DENY` and `frame-ancestors 'none'`, so no page can frame the
  dashboard.
- `X-Content-Type-Options: nosniff`.

## Native processes run without isolation

A `process` resource is a program started on your machine with your rights.
Unlike a container, nothing isolates it: it sees your files, your environment
and your network. Treat the `command` of a `process` like any command you would
type in your own terminal, and do not run a manifest you have not read.

## A host shared with other users

On a machine with several local accounts, every user can connect to the loopback
port. The control plane cannot tell them apart from you.

The file `.lightshuttle/<project>/control.url` holds the address of the control plane.
Setting strict permissions on it does not help: another user can find the port
with a port scan or a process list. Do not run `lightshuttle up` on a host you
share with people you do not trust.

## Reaching it from another machine

Use one of these:

- An SSH tunnel to the loopback port, for example
  `ssh -L 9000:127.0.0.1:<port> your-host`.
- A reverse proxy that authenticates the caller and forwards to the loopback
  port.

Exposing the port directly on a network interface is not supported. There is no
authentication to fall back on, and the `Host` check rejects any name that is not
a loopback one.

## Limits on open websockets

The dashboard and the CLI use `/ws/logs/{name}` and `/ws/events`. All the
websockets open at once share one cap, 64 by default. When the cap is reached,
the next request gets a `503` with `{"error":"too many websocket connections"}`
and no upgrade happens. A slot is freed when its socket ends, whatever the
reason.

An embedder of `lightshuttle-control` changes the cap with
`ControlState::with_websocket_limit`. The `lightshuttle` command has no option
for it.

A subscriber on `/ws/events` that falls behind has lost events. The server closes
it at the first lag with code `1013` and the reason
`subscriber lagged; reconnect`, so no client keeps a stream it believes complete.

## What the API says about failures

When a runtime operation fails, the API answers with a fixed message that names
the kind of failure and points to the `lightshuttle up` logs. It does not repeat
the runtime error, which can hold host paths, image references and daemon
output. The full error and its causes go to the log.

Two fields are different on purpose: `last_error` in a resource view and the
`resource_failed` event. They carry the message you need to fix your own stack,
such as a program that was not found or a failing healthcheck. They describe
your own machine and your own manifest, and hiding them would break the
diagnosis. The API reference lists the fixed messages in
[`docs/spec/control-api.md`](https://github.com/nubster-opensources/lightshuttle/blob/main/docs/spec/control-api.md).

## Host paths in the manifest

A relative host path in the manifest, such as a bind mount or a working
directory, is refused when a `..` component takes it out of the project folder.
Symbolic links are not resolved. A path that
looks safe can still point elsewhere if a link on the way leads out of the
folder. The check lives in `crates/lightshuttle-manifest/src/host_paths.rs`.
You write the manifest, so LightShuttle trusts the paths in it, as it trusts the
commands.

See also [`SECURITY.md`](https://github.com/nubster-opensources/lightshuttle/blob/main/SECURITY.md)
for how to report a vulnerability.
