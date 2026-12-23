# Dashboard walkthrough

The LightShuttle dashboard is served on the same `127.0.0.1:<port>`
the orchestrator boots when you run `lightshuttle up`. The URL is
printed to the terminal and saved to
`.lightshuttle/<project>/control.url`, next to the manifest, for
discovery by other client commands. The printed address ends with an
access token that changes at each start: the dashboard refuses a browser
that has not opened it once. This walkthrough boots a small
three-resource stack and visits each dashboard page.

## 1. Boot a three-resource stack

Use the example shipped at `examples/03-full-stack`. Its manifest
(trimmed to the parts this walkthrough uses) declares a Postgres
database, a Redis cache, a plain `worker` container and an `api` built
from a Dockerfile that publishes port 8080:

```yaml
project:
  name: full-stack
resources:
  api_db:
    postgres:
      version: "16"
      database: api
  cache:
    redis:
      version: "7"
  worker:
    container:
      image: alpine:3.20
      command: ["sh", "-c", "echo worker booting && sleep 3600"]
  api:
    dockerfile:
      context: ./apps/api
      dockerfile: Dockerfile
      target: dev
      ports:
        - 8080
      depends_on:
        - worker
```

From that directory:

```bash
lightshuttle up
```

The boot log advertises the dashboard URL in colour, for example:

```text
LightShuttle dashboard ready at http://127.0.0.1:54321/?token=<token>
```

Once every resource is ready, `lightshuttle up` prints where each published
port can be reached, once, under that line. Only `api` publishes a port
here, so it is the only line:

```text
Resources ready:
  api  http://localhost:8080/
```

Open the dashboard URL in a browser, token included. The browser is sent to
the same address without the token and keeps a session cookie. See the
[security model](../explanation/security.md#the-access-token).

## 2. Index page (`/`)

The index lists every resource declared in the manifest, plus the
OpenTelemetry collector `lightshuttle_otel` that `up` adds by default:

| Name   | Kind       | Status  | Healthy | Image              | Addresses                 | Actions       |
| ------ | ---------- | ------- | ------- | ------------------ | ------------------------- | ------------- |
| api_db | postgres   | running | yes     | postgres:16-alpine |                           | Stop, Restart |
| cache  | redis      | running | yes     | redis:7-alpine     |                           | Stop, Restart |
| worker | container  | running | yes     | alpine:3.20        |                           | Stop, Restart |
| api    | dockerfile | running | yes     | full-stack-api     | `http://localhost:8080/`  | Stop, Restart |

- The status column refreshes every two seconds via an HTMX poll on
  `/_partials/resources`. No full page reload, no flicker.
- The buttons of the **Actions** column depend on the status of the row:
  **Start** (resource `stopped` or `failed`), **Start only this**
  (`stopped` resource that has dependents which could be started with
  it: starts it without them), **Stop** (`running` or `failed`) and
  **Restart** (`running` only). Each button posts to
  `/api/resources/{name}/start`, `/start?cascade=false`, `/stop` or
  `/restart` and returns 202 immediately. The poll picks up the change
  on the next refresh. See
  [On-demand resources](../how-to/on-demand-resources.md) for the
  semantics.
- A resource declared with `start: manual` carries a **manual** badge
  next to its name: `up` leaves it stopped until you press **Start**.
- Each row name is a link to the detail page.
- The **Addresses** column lists where each published port can be reached
  from your machine. An `http` or `https` address is a link that opens in a
  new tab; a `tcp` address, and every `postgres` or `redis` address, is plain
  `host:port` text to copy. A resource that has not started, or has stopped,
  shows none. The same list is returned as `addresses` by
  `GET /api/resources` and `GET /api/resources/{name}`, as an array of
  `{ "host", "port", "url" }` objects where `url` is `null` for a `tcp`
  address and the array is empty when nothing is published.

## 3. Resource detail (`/resources/api`)

The detail page shows the full metadata block:

- Kind: `dockerfile` (it can also be `container`, `postgres`, `redis` or
  `process`)
- Status: `running`
- Healthy: yes
- Image: `full-stack-api`
- Addresses: one entry per published port, shown only when there is one.
- Exit code: only when the resource has exited with a code.
- Last error: only when a terminal failure has occurred.

Below the metadata, a live log pane streams `stdout` and `stderr` of
the resource via the `/ws/logs/{name}` WebSocket. The pane scrolls
automatically; `[stderr]` entries are prefixed for distinction.

The page exposes the same status-dependent buttons as the index
(**Start**, **Start only this**, **Stop**, **Restart**), targeting the
same REST endpoints.

## 4. Visual smoke checklist

When you visit the running dashboard for the first time, the
following should be true:

- [ ] `GET /` returns HTML containing the project badge and one row
      per resource.
- [ ] The HTMX library is fetched from `/_assets/htmx.min.js` and the
      stylesheet from `/_assets/style.css`. Both responses include a
      `Cache-Control: public, max-age=3600` header.
- [ ] Stopping a container externally (for example, via the system
      Docker CLI) is reflected on the index within two seconds.
- [ ] Clicking **Restart** on a running resource shows the row going
      `running` → `starting` → `running` again without a full page
      reload.
- [ ] `GET /resources/{unknown}` returns `404 Not Found`.
- [ ] The detail log pane begins streaming as soon as the page loads
      and reports `[log stream closed]` when the resource is stopped.

When all six boxes are ticked, the dashboard is working as intended.
