# LightShuttle Manifest Specification, version `v0`

This document specifies the `lightshuttle.yml` manifest format consumed by
LightShuttle. It is the contract between the developer who writes
the manifest and the orchestrator that interprets it.

## Status

`v0` is the stable manifest format shipped with LightShuttle v0.1.0 and
extended without breaking change through v0.6.0. It is frozen: breaking changes produce a `v1` specification published
alongside this one.

## Scope

LightShuttle is a **developer-time orchestrator**. The manifest describes
the resources that make up a development stack: databases, caches,
containers, locally built images, optional native processes. The same
manifest is later transformed into production artefacts
(`docker-compose.yml`, Kubernetes resources, Helm chart) by the
`lightshuttle export` command.

The following are explicitly out of scope of this manifest, regardless of
demand:

- Production runtime concerns (autoscaling, rollout strategies,
  control plane configuration).
- Service mesh primitives (sidecars, mTLS, traffic policies).
- CI/CD pipeline declarations.

## Document conventions

The key words **MUST**, **MUST NOT**, **SHOULD**, **SHOULD NOT**, **MAY**
and **OPTIONAL** in this document are to be interpreted as described in
[RFC 2119][rfc2119] when, and only when, they appear in all capitals.

[rfc2119]: https://www.rfc-editor.org/rfc/rfc2119

In all YAML examples, comments starting with `#` are informative and not
part of the file format.

## File location and discovery

The manifest file is named `lightshuttle.yml` and lives at the root of the
project that it describes. The CLI **MUST** search for it in the current
working directory first, then walk up parent directories until it finds
one. The first match wins, in the spirit of `cargo` looking for
`Cargo.toml`.

The `--file <path>` global flag overrides the discovery and points the CLI
directly to the manifest. When `--file` is provided, no upward search
takes place.

The file **MUST** be UTF-8 encoded and **MUST** parse as valid YAML 1.2.

## Editor integration

The JSON Schema corresponding to this specification is published at
`docs/spec/manifest-v0.schema.json` in the LightShuttle repository.
Editors that follow the `yaml-language-server` convention pick it up
automatically when the manifest starts with the modeline:

```yaml
# yaml-language-server: $schema=https://raw.githubusercontent.com/nubster-opensources/lightshuttle/main/docs/spec/manifest-v0.schema.json
project:
  name: my-app
# ...
```

With the modeline in place, Visual Studio Code (with the YAML
extension), IntelliJ-family IDEs and neovim through
`yaml-language-server` provide autocompletion of fields, inline
validation of values and hover documentation taken from the Rust
doc comments.

The schema is regenerated from the Rust types of the
`lightshuttle-manifest` crate by `cargo xtask schema` and the
continuous integration pipeline rejects any change that lets the
on-disk schema drift from the model.

## Top-level structure

```yaml
project:
  name: my-app
resources:
  api_db:
    postgres:
      version: "16"
  api:
    container:
      image: my-org/api:1.0
```

These top-level sections are recognised in `v0`:

| Section | Required | Purpose |
|---|---|---|
| `project` | yes | Identity of the project as a whole. |
| `resources` | yes | The set of declared resources. |
| `dashboard` | no | Settings of the local control plane. See [The `dashboard` section](#the-dashboard-section). |
| `observability` | no | Settings of the bundled collector. See [The `observability` section](#the-observability-section). |
| `export` | no | Per-target overrides of `lightshuttle export`. See the [export spec](export.md). |

A `lightshuttle` discriminator field at the top level is **OPTIONAL** in
`v0`. When present, it **MUST** equal the string `"v0"`. When absent, the
CLI treats the file as `v0`. Future major versions of the specification
will introduce their own discriminator (`"v1"`, `"v2"`) and the field
will become **REQUIRED** for those versions, while remaining absent-means-v0
for backward compatibility.

Any unknown top-level field **MUST** produce a hard error at load time: the
model denies unknown fields, so there is no warning level and `--strict`
changes nothing. Keywords reserved for later versions are refused the same
way (see [Forward compatibility](#forward-compatibility)).

## The `project` section

```yaml
project:
  name: my-app
  version: "0.1.0"        # optional
  description: "Some text" # optional
```

| Field | Type | Required | Default | Description |
|---|---|---|---|---|
| `name` | string | yes | - | Project identifier, used as a prefix in container names (the effective name of the instance: the project name for the primary instance, `<project>.<key>` for a fork). **MUST** match `^[a-z][a-z0-9_-]{0,31}$`. |
| `version` | string | no | none | Free-form version label. Informational only; LightShuttle does not interpret it. |
| `description` | string | no | none | Free-form description shown in the dashboard. |

Additional fields under `project` **MUST** produce a hard error at load time.
They are reserved for future versions.

## The `dashboard` section

```yaml
dashboard:
  port: 7000   # optional
```

| Field | Type | Required | Default | Description |
|---|---|---|---|---|
| `port` | integer | no | random free port | Fixed TCP port of the control plane HTTP server (dashboard and API). `0` is refused; `1` to `65535` is accepted. The `--control-port` flag takes precedence over it. |

When the whole section is absent, the runtime picks a random free port. The
control plane binds to the loopback interface only.

## The `observability` section

```yaml
observability:
  otel:
    enabled: false   # optional
```

| Field | Type | Required | Default | Description |
|---|---|---|---|---|
| `otel.enabled` | boolean | no | `true` | Whether the bundled OpenTelemetry collector starts alongside the resources. The `--no-otel` flag disables it as well. `/metrics` stays available either way. See the [observability spec](observability.md). |

## The `resources` section

```yaml
resources:
  <resource_name>:
    <kind>:
      <kind-specific fields>
```

The `resources` value is a YAML mapping where each key is a **resource
name** and each value is a single-entry mapping whose key is the
**resource kind** and whose value is the kind-specific configuration.

This shape is **externally tagged**: the resource kind is the key inside
the resource entry, not a sibling field named `kind`. The shape was chosen
for compactness and for alignment with idioms familiar to Helm and
GitHub Actions users.

### Resource names

A resource name **MUST** match the regular expression
`^[a-z][a-z0-9_-]{0,31}$`. Lowercase, ASCII letter first, then letters,
digits, underscores or hyphens, up to 32 characters total.

A resource name **MUST** be unique within the manifest. A name declared twice
under `resources` is a hard error naming the resource: it is never resolved by
keeping the last declaration.

### Recognised resource kinds in `v0`

| Kind | Purpose |
|---|---|
| `postgres` | PostgreSQL database. |
| `redis` | Redis key-value store. |
| `container` | Arbitrary container pulled from an image registry. |
| `dockerfile` | Arbitrary container built locally from a Dockerfile. |
| `process` | Native program run on the developer's machine. See [Resource kind: `process`](#resource-kind-process). |

A resource entry **MUST** contain exactly one kind key. Multiple kind keys
under the same resource **MUST** produce a hard error at validate time.

Unknown kinds **MUST** produce a hard error at validate time.

### Common fields

The following fields are recognised on every resource kind:

| Field | Type | Required | Default | Description |
|---|---|---|---|---|
| `depends_on` | list of strings | no | `[]` | Explicit dependency resource names. |
| `healthcheck` | object | no | kind-specific built-in | Override the default healthcheck. Accepted on `postgres`, `redis`, `container` and `dockerfile`; a `process` has no healthcheck. See [Healthcheck](#healthcheck). |

Resources of kind `container`, `dockerfile` and `process` also accept `start`,
described in [Start mode](#start-mode).

Implicit dependencies are also created by `${resources.<name>.*}`
interpolation. They are merged with `depends_on` and de-duplicated.

### Resource kind: `postgres`

```yaml
api_db:
  postgres:
    version: "16"        # optional
    database: api        # optional, default = resource name
    user: postgres       # optional, default "postgres"
    password: ${env.DB_PWD:-}  # optional, default = generated
    port: 5432           # optional
    volume: true         # optional
    healthcheck: ...     # optional
    depends_on: []       # optional
```

| Field | Type | Required | Default | Description |
|---|---|---|---|---|
| `version` | string | no | `"16"` | Major version. Expanded to `postgres:<version>-alpine` by the runtime. |
| `image` | string | no | derived from `version` | Full image reference. When set, takes precedence over `version`. |
| `database` | string | no | resource name | Initial database name. **MUST** match `^[a-z][a-z0-9_]{0,62}$`: at most 63 bytes, the identifier limit of PostgreSQL. |
| `user` | string | no | `"postgres"` | Superuser name. |
| `password` | string | no | random | Superuser password. When omitted, the orchestrator generates a 24-character random password at `up` time, drawn once per run and shared by the database and every resource that references it. A restart or an on-demand start of the database keeps it. When the resource keeps its data in a named or bind volume (the default for `postgres`), the value is also remembered across `up` in `.lightshuttle/<project>/generated-secrets.json`, so an existing data directory never rejects a freshly drawn password; the password is stored in clear text, so LightShuttle writes `.lightshuttle/.gitignore` (containing `*`) when it creates the state directory, unless one exists already, and never overwrites it; the file is owner-only on Unix, inherits the permissions of the project folder on Windows, is never logged, and is kept by `down`. With `volume: false` nothing is written to disk. |
| `port` | integer | no | first free port from `5432` | Host port published toward the fixed container port `5432`. When unset, the first port from `5432` upwards that no other resource declares is assigned, in declaration order. Two resources declaring the same host port are refused at load time. |
| `volume` | boolean or string | no | `true` | `true` = managed named volume `lightshuttle.<project>.<resource>.data` (kept by `down`, deleted by `down --volumes`; only this derived volume is managed, a volume you name is never deleted), `false` = ephemeral (data lost on `down`), string = explicit named volume. |
| `healthcheck` | object | no | `pg_isready -U <user>` | Override. |
| `depends_on` | list of strings | no | `[]` | Explicit dependencies. |

Exposed properties (consumable through `${resources.<name>.<property>}`):

| Property | Description |
|---|---|
| `host` | Hostname reachable by the consumer. A container reads the resource name; a `process` reads `127.0.0.1`. |
| `port` | Port reachable by the consumer. A container reads the fixed container port `5432`; a `process` reads the published host port. |
| `database` | Database name. |
| `user` | Username. |
| `password` | Password. |
| `url` | Convenience full URL `postgres://<user>:<password>@<host>:<port>/<database>`, rendered for the consumer like `host` and `port`. The user and the password are percent encoded. |

### Resource kind: `redis`

```yaml
cache:
  redis:
    version: "7"
    password: ""         # optional, default empty (no auth)
    port: 6379
    volume: true
    healthcheck: ...
    depends_on: []
```

| Field | Type | Required | Default | Description |
|---|---|---|---|---|
| `version` | string | no | `"7"` | Major version. Expanded to `redis:<version>-alpine`. |
| `image` | string | no | derived from `version` | Full image reference. Takes precedence over `version`. |
| `password` | string | no | empty | Optional auth password. Empty string disables auth. |
| `port` | integer | no | first free port from `6379` | Host port published toward the fixed container port `6379`. When unset, the first port from `6379` upwards that no other resource declares is assigned, in declaration order. Two resources declaring the same host port are refused. |
| `volume` | boolean or string | no | `true` | Persistent volume. |
| `healthcheck` | object | no | `redis-cli ping \| grep -q PONG` | Override. Fails unless the server answers `PONG`; authenticates through `REDISCLI_AUTH` when a password is set. |
| `depends_on` | list of strings | no | `[]` | Dependencies. |

Exposed properties:

| Property | Description |
|---|---|
| `host` | Hostname reachable by the consumer: the resource name for a container, `127.0.0.1` for a `process`. |
| `port` | Port reachable by the consumer: `6379` for a container, the published host port for a `process`. |
| `password` | Password (empty when auth disabled). |
| `url` | Convenience URL `redis://[:<password>@]<host>:<port>`, rendered for the consumer like `host` and `port`. The password is percent encoded. |

### Resource kind: `container`

```yaml
api:
  container:
    image: my-org/api:1.0       # required
    ports:                       # optional
      - 8080                     # short form: host port = container port
      - "9090:9090"              # full form: host:container
    env:                         # optional
      LOG_LEVEL: info
    secrets:                     # optional
      DATABASE_URL: ${resources.api_db.url}
    volumes: []                  # optional
    entrypoint: null             # optional
    command: null                # optional
    working_dir: null            # optional
    start: automatic             # optional
    depends_on: []
    healthcheck: ...
```

| Field | Type | Required | Default | Description |
|---|---|---|---|---|
| `image` | string | yes | - | Full image reference. An untagged reference is accepted and left to the container daemon, no warning is emitted. |
| `ports` | list | no | `[]` | Port mappings. See [Port mappings](#port-mappings). |
| `env` | map of string to string | no | `{}` | Environment variables. Values support interpolation. |
| `secrets` | map of string to string | no | `{}` | Sensitive environment variables. Values support interpolation and exporters never embed their resolved values. A key MUST NOT also appear in `env`. |
| `volumes` | list of strings | no | `[]` | Volume mappings. See [Volume mappings](#volume-mappings). |
| `entrypoint` | string or list of strings | no | image default | Entrypoint override. A list is the exec form. A string runs as `sh -c "<string>"`. An empty list and a blank string are refused. A string `entrypoint` together with a non-empty `command` is refused, because under `sh -c` the `command` would never reach the entrypoint; write the `entrypoint` as a list instead. |
| `command` | string or list of strings | no | image default | Command override. |
| `working_dir` | string | no | image default | Working directory inside the container. |
| `start` | `automatic` or `manual` | no | `automatic` | See [Start mode](#start-mode). |
| `depends_on` | list of strings | no | `[]` | Explicit dependencies. |
| `healthcheck` | object | no | none | Optional healthcheck. |

Exposed properties:

| Property | Description |
|---|---|
| `host` | Hostname reachable by the consumer. A container reads the resource name; a `process` reads `127.0.0.1`. |
| `ports` | Comma separated list of ports. A container consumer reads the declared container ports; a `process` consumer reads the published host ports and also gets a `port` property holding the first one. A `process` depending on a container that publishes no port is refused. |

### Resource kind: `dockerfile`

```yaml
frontend:
  dockerfile:
    context: ./apps/frontend     # required
    dockerfile: Dockerfile       # optional
    build_args: {}               # optional
    target: null                 # optional
    ports: []
    env: {}
    secrets: {}
    volumes: []
    entrypoint: null
    command: null
    working_dir: null
    start: automatic
    depends_on: []
    healthcheck: ...
```

In addition to the same fields as `container` (except `image`):

| Field | Type | Required | Default | Description |
|---|---|---|---|---|
| `context` | string | yes | - | Build context path, relative to the manifest file. |
| `dockerfile` | string | no | `"Dockerfile"` | Dockerfile path within the context. |
| `build_args` | map of string to string | no | `{}` | Build-time arguments passed to `docker build`. |
| `target` | string | no | none | Multi-stage build target. |

Exposed properties are the same as `container`.

### Resource kind: `process`

A `process` runs a native program on the developer's machine, next to the
containers of the stack: a compiler in watch mode, a worker being debugged.
It is a long-running service. The program starts in its own process group and
is supervised for as long as `lightshuttle up` runs.

```yaml
worker:
  process:
    command: ["npm", "run", "dev"]   # required
    working_dir: ./apps/worker       # optional
    env:                             # optional
      DATABASE_URL: ${resources.api_db.url}
    port: 5000                       # optional
    start: automatic                 # optional
    depends_on: [api_db]             # optional
```

| Field | Type | Required | Default | Description |
|---|---|---|---|---|
| `command` | list of strings | yes | - | Program followed by its arguments. Always a list, never a single string, and never run through a shell. The first element is resolved against `PATH`, honouring `PATHEXT` on Windows. An empty list is refused. |
| `working_dir` | string | no | manifest directory | Working directory. A relative path is anchored on the manifest directory, not on the directory `lightshuttle` was invoked from. Taken literally: a value containing `${`, escaped form included, is refused. |
| `env` | map of string to string | no | `{}` | Environment variables injected on top of those the runtime provides. Values support interpolation. A reference to another resource is rendered from the point of view of a host process (see [Discovery between containers and processes](#discovery-between-containers-and-processes)). |
| `port` | integer or object | no | none | Port the process listens on. Either an integer from `1` to `65535`, or `{ port: 5000, scheme: tcp }` with `scheme` one of `http`, `https` or `tcp`. `0` is refused in both forms. Without a declared scheme the address is presented as `http`. |
| `start` | `automatic` or `manual` | no | `automatic` | See [Start mode](#start-mode). |
| `depends_on` | list of strings | no | `[]` | Explicit dependencies. |

A `process` accepts no other field: there is no `image`, `ports`, `volumes`,
`secrets`, `entrypoint` or `healthcheck`, and any of them is a hard error.

A process carries no health probe. Once started, it is reported `healthy` as
soon as it is seen still alive, and a dependent starts then. Any exit of the program, whatever
its status, is a failure: a dependent waits for its antecedent to stand up,
not to finish. The only exception is a `manual` process, which becomes
`stopped` when it exits with status `0`.

`down`, `ps` and `restart` cover a process as they cover a container. Its
output is kept in a bounded in-memory buffer of the supervisor, never written
to disk, and is read from the dashboard served by the `lightshuttle up` that
started it; `lightshuttle logs` refuses a process and says so. Native processes
started by `up` are recorded in `.lightshuttle/<project>/processes.json` next
to the manifest, so the next `up` or `down` reclaims a process group left
behind by an aborted run. `up` holds one lock per project,
`.lightshuttle/<project>/up.lock`, naming the supervisor by process number and
start time: a second `up` of the same project is refused, and the lock of a
supervisor that died is taken over. A project made only of `process` resources needs no
container daemon.

The runtime provides every process the variable `LIGHTSHUTTLE_BIND_ADDRESS`,
the address a server started as a process **SHOULD** bind to. It is the
loopback address on Docker Desktop and in a project holding no container, and
the project network gateway on a Linux engine, where a container cannot reach
the host loopback.

Exposed properties (consumable through `${resources.<name>.<property>}`),
only when `port` is declared:

| Property | Description |
|---|---|
| `host` | Address of the process as seen by the consumer. |
| `port` | The declared port number, whichever form declared it. |

A `process` exposes no `url`: it declares a port, never a protocol. A process
declaring no `port` exposes no property at all, so a bare `depends_on` on it
only waits.

The following are hard errors naming the resources involved:

- a reference to the `url` of a process;
- a reference to the `host` or the `port` of a process declaring no `port`;
- a `process` depending on a `container` or `dockerfile` that publishes no
  port, since a process reaches a container only through a published port;
- an empty `command`, a `port` of `0`, a `${` in `working_dir`.

`lightshuttle export` refuses any manifest holding a `process`, naming every
such resource.

### Discovery between containers and processes

A `${resources.<name>.host}` reference is rendered for the kind of resource
that reads it, because a container and a native process do not reach a service
by the same address. A native process is not attached to the project network.

| Reader | Target | `host` |
|---|---|---|
| container | container, `postgres`, `redis` | the resource name, resolved by the project network |
| container | process | `host.docker.internal` |
| process | container, `postgres`, `redis` | `127.0.0.1`, with the port published on the host |
| process | process | the bind address of the project (see `LIGHTSHUTTLE_BIND_ADDRESS`), with the port of the process |

Every container started by `lightshuttle up` carries an extra host for
`host.docker.internal`, which is what lets a container reach a process on a
Linux engine. It is `host-gateway` on Docker Desktop, and the project network
gateway, the address the process listens on, on any other engine. The measurements behind this model are in the
[process networking note](../design/process-networking.md).

### Port mappings

A port mapping entry **MAY** be:

- An **integer** `8080`: the container port. The host port equals the
  container port. This is the recommended form.
- A **string** `"9090:9090"`: explicit host:container mapping.
- A **string** `"127.0.0.1:9090:9090"`: explicit bind address and mapping.
  The host address **MUST** be an IP address, a host name is refused naming
  it. An IPv6 address is written between brackets: `"[::1]:8080:80"`. An
  empty host address such as `":8080:80"` is refused.
- An **object** `{ mapping: "9000:9000", scheme: tcp }`: the same mapping,
  integer or string, plus the scheme the published address is presented under.
  `mapping` and `scheme` are both required, and `scheme` is one of `http`,
  `https` or `tcp`. An unknown scheme is refused naming the resource and the
  field.

A port without a host address is published on `127.0.0.1`, never on every
interface.

The `scheme` only decides how the address is shown on the dashboard, in
`GET /api/resources` and by `lightshuttle up`: `http` and `https` give a link,
`tcp` gives `host:port` text. Without a declaration the scheme is `https` when
the container port is `443` or `8443`, and `http` otherwise; `postgres` and
`redis` are always `tcp`. Exports ignore the scheme.

Two resources declaring the same host port are refused at load time, naming
both; the runtime never rewrites a clashing host port.

### Volume mappings

A volume entry **MAY** be:

- A **string** `"./data:/var/lib/data"`: explicit host path to container
  path mapping.
- A **string** `"named-volume:/var/lib/data"`: named volume to container
  path mapping.

Relative host paths are resolved against the manifest directory.

A mapping is taken literally and is never interpolated. A mapping that
contains `${`, escaped `${{` included, is rejected at load time, naming the
resource and the mapping.

A mapping carries **exactly two fields**, a source and a target. Mount
options such as `:ro` are not supported, and a mapping that carries a third
field is rejected with a diagnostic naming it. Folding the extra field into
the target would mount at a path the manifest never declared.

A source is read as a host path when it starts with `.` or `/`, or when it is
drive qualified, as in `C:\project\data` or `C:/project/data`. Drive letters
are recognised on every platform, so a manifest reads the same way wherever
the export runs. A single letter followed by a colon is otherwise a legal
volume name: `c:/data` mounts the volume `c` at `/data`, because a mapping
must carry two fields and that is the only reading that does.

### Healthcheck

The `healthcheck` object follows the Docker Compose convention:

| Field | Type | Required | Default | Description |
|---|---|---|---|---|
| `test` | list of strings | yes | - | Command to run; first element **SHOULD** be `"CMD"` or `"CMD-SHELL"`. |
| `interval` | duration string | no | `"5s"` | Between checks. |
| `timeout` | duration string | no | `"3s"` | Per check. |
| `retries` | integer | no | `5` | Consecutive failures before considered unhealthy. |
| `start_period` | duration string | no | `"5s"` | Grace period after start. |

Duration strings are a decimal number followed by one unit among `ns`, `us`,
`ms`, `s`, `m`, `h`: `"5s"`, `"500ms"`, `"1.5m"`. The abbreviated decimal forms
`".5s"` and `"5.s"` are accepted. A compound form such as `"1m30s"` is not.

The same parser serves validation, `up` and `export`, so a duration accepted by
`lightshuttle validate` is never refused later. A value too large to represent,
and a positive value shorter than one nanosecond, are both reported rather than
silently saturated or zeroed.

When the manifest declares no `healthcheck`, a `HEALTHCHECK` shipped by the
image applies, and the resource has 60 seconds to pass it. A declared
`healthcheck` replaces it, and `test: ["NONE"]` turns it off. The Kubernetes
and Helm exports do not recognise `NONE`.

## Dependencies and ordering

Dependencies between resources are declared in two ways:

1. **Explicit** via `depends_on`.
2. **Implicit** via interpolation: writing
   `${resources.api_db.url}` inside `api`'s `env` declares a dependency
   from `api` on `api_db`.

The two sources are merged and de-duplicated. A dependency on a resource
that does not exist **MUST** produce a hard error at validate time.

A dependency cycle **MUST** produce a hard error at validate time, with
all resources involved in the cycle named in the error message.

The orchestrator starts resources in topological order. Independent
branches **MAY** start in parallel. A resource **MUST** be considered
ready before any dependent resource starts. Readiness is decided by:

- A successful healthcheck if one is defined, in the manifest or by the image.
- The container reporting a `running` state if neither defines one.

Shutdown follows the reverse order.

## Networking

Since v0.4.0, each project runs on a dedicated Docker bridge network
created at `up` time and removed at `down` time. The network is named
`lightshuttle-<project>`, where `<project>` is the project name
normalised to a DNS label. A name that already is a DNS label is kept as
it is; any other name (an underscore, an upper case letter, a trailing
separator) receives a deterministic suffix derived from it, so two distinct
project names never share a network.

Every container joins the project network with a DNS alias equal to its
resource name. A native `process` does not join it: see
[Discovery between containers and processes](#discovery-between-containers-and-processes). Containers of the same project therefore reach each
other by resource name, which is what the `host` property of a resource
resolves to. Containers of different projects are isolated by
construction: they sit on different networks.

## Variable interpolation

The manifest supports string interpolation in resource configuration
values. Three sources are recognised:

| Syntax | Meaning |
|---|---|
| `${resources.<name>.<property>}` | Exposed property of another resource. Creates an implicit dependency on `<name>`. |
| `${env.<NAME>}` | Environment reference. A reference without a default that resolves to nothing **MUST** abort `lightshuttle up` at boot time; see [Environment resolution](#environment-resolution). |
| `${env.<NAME>:-<default>}` | Host environment variable with default. The default is used when the variable is unset **or** empty. |

To emit a literal `${...}` sequence, use the escape form `${{...}}`.

Volume mappings of `container` and `dockerfile` resources are the exception:
they are never interpolated, and a mapping containing `${`, escaped form
included, is rejected at load time (see [Volume mappings](#volume-mappings)).

```yaml
api:
  container:
    image: my-org/api:1.0
    env:
      DATABASE_URL: ${resources.api_db.url}
      LOG_LEVEL: ${env.LOG_LEVEL:-info}
      LITERAL: ${{not.interpolated}}     # emits the string "${not.interpolated}"
```

### Resolution semantics

- Interpolation **MUST** happen at `lightshuttle validate` time for
  syntactic correctness, and again at `lightshuttle up` time for
  runtime values.
- Interpolation **MUST** be performed exactly once per occurrence;
  the result is not re-scanned for further interpolation.
- An unknown resource property in `${resources.<name>.<property>}`
  **MUST** produce a hard error at validate time.
- Cyclic references (`a.url` referencing `b.url` referencing `a.url`)
  follow the same cycle rule as `depends_on` and produce a hard error.

### Environment resolution

Since v0.4.0, `${env.<NAME>}` references resolve from two sources:

1. A dotenv file. By default the CLI loads `.env` from the current
   working directory when it exists. The `--env-file <path>` flag on
   `lightshuttle up` and `lightshuttle secrets check` points to an
   explicit file instead, which then **MUST** exist.
2. The process environment.

When both sources define the same name, the dotenv file **MUST** win. A
variable set to an empty string **MUST** be treated as unset.

`lightshuttle up` **MUST** refuse to boot while any `${env.<NAME>}`
reference without a default resolves to nothing, naming every missing
variable. `lightshuttle secrets check` reports each referenced variable
with its status and source (dotenv file, process environment, default
or missing) without starting anything, and **MUST** exit non-zero when
at least one required variable is missing.

## Lifecycle

The lifecycle of a resource is driven by the orchestrator. The manifest
**MAY** influence it through fields described above; this section
documents the default behaviour.

### Startup policy

For every resource, the default startup policy is `wait_for_health`:

1. The resource is started.
2. If a `healthcheck` is defined, in the manifest or by the image, the
   orchestrator waits for the first successful check before considering the
   resource ready.
3. If neither defines one, the resource is considered ready as soon as the
   container reports a `running` state.

Dependent resources **MUST NOT** start before their dependencies are
ready.

A resource declared `start: manual` is the exception: see
[Start mode](#start-mode).

### Start mode

`container`, `dockerfile` and `process` accept `start: automatic` (the
default) or `start: manual`. `postgres` and `redis` are always `automatic`.

A `manual` resource is registered by `lightshuttle up` but left `stopped`
until it is started on request, through the dashboard or
`POST /api/resources/{name}/start`; the stack is considered started without
waiting for it. A resource that ends on its own is followed: a `manual`
resource exiting with status `0` becomes `stopped`, any other end, and any end
of an `automatic` resource, is `failed`.

An `automatic` resource **MUST NOT** depend on a `manual` one, whether through
`depends_on` or through a `${resources.<name>.*}` reference: such a manifest is
a hard error naming both resources.

### Shutdown

On `SIGINT` or `SIGTERM`, the CLI initiates a coordinated shutdown:

1. Resources are sent `SIGTERM` in reverse topological order.
2. Each resource has a configurable grace period (default 10 seconds)
   to exit cleanly.
3. After the grace period, `SIGKILL` is sent.

A second `SIGINT` during shutdown **MUST** trigger an immediate `SIGKILL`
to every running resource.

## Validation

The `lightshuttle validate` command parses, type-checks and
interpolates the manifest without starting anything. Its outputs are:

- Exit code `0` and a one-line summary on stdout: the manifest is valid.
- Exit code `1` and a diagnostic on stderr: the manifest is invalid.

The reference implementation has no warning level: every condition it would
warn about is already a hard error, so the `--strict` flag is accepted and
changes nothing. It stays on the command line so that it keeps its meaning the
day a warning is introduced. Continuous integration pipelines **MAY** pass it.

The list of errors is normative and defined throughout this specification by
the keywords MUST and MUST NOT.

## Conformance

A conformant implementation of `v0`:

- **MUST** accept any manifest that satisfies every MUST and MUST NOT
  rule in this document.
- **MUST** reject any manifest that violates a MUST or MUST NOT rule.
- **MUST** support every resource kind listed in
  [Recognised resource kinds in v0](#recognised-resource-kinds-in-v0).
- **MUST** support the `lightshuttle: "v0"` discriminator and the
  absent-means-v0 default.
- **MAY** emit a warning for a SHOULD or SHOULD NOT rule violation.
- **MAY** emit additional warnings beyond those defined here.

## Examples

### Hello world

A single Postgres database and a container that reads its connection
string. Six lines.

```yaml
project:
  name: hello
resources:
  db:
    postgres:
      version: "16"
  app:
    container:
      image: alpine
      command: ["sh", "-c", "echo $DATABASE_URL"]
      env:
        DATABASE_URL: ${resources.db.url}
```

### Real-world example

A Postgres database, a Redis cache, an API container and a frontend
built locally from a Dockerfile. Around twenty lines.

```yaml
project:
  name: my-app
  version: "0.1.0"

resources:
  cache:
    redis:
      version: "7"

  api_db:
    postgres:
      version: "16"

  api:
    container:
      image: my-org/api:1.0
      env:
        DATABASE_URL: ${resources.api_db.url}
        REDIS_URL: ${resources.cache.url}
        LOG_LEVEL: ${env.LOG_LEVEL:-info}
      ports:
        - 8080

  frontend:
    dockerfile:
      context: ./apps/frontend
      target: dev
      env:
        API_URL: http://${resources.api.host}:8080
      ports:
        - 3000
```

### See also

- [Getting started tutorial](../book/src/tutorials/getting-started.md), a
  ten-minute walkthrough of the install, the first manifest and a
  multi-resource stack.
- [`examples/`](../../examples/), six runnable manifests of growing
  complexity, validated against this specification.

## Forward compatibility

Several optional extensions have shipped since `v0` without breaking
it: the `dashboard:` and `observability:` top-level sections, the `export:`
top-level section (see the [export spec](export.md)), the
[environment resolution](#environment-resolution) and
[networking](#networking) behaviours introduced in v0.4.0, and, in v0.6.0,
the [`process` resource kind](#resource-kind-process), the
[`start` mode](#start-mode), `entrypoint`, `secrets` and the object form of
[port mappings](#port-mappings).

The following are explicitly **not** part of `v0` but are reserved for
later versions. Until they ship, using their keywords at the top level or
inside a resource is a hard error at load time, like any unknown field. No
release of the [roadmap](../explanation/roadmap.md) commits to them yet.

| Keyword | Topic |
|---|---|
| resource kinds `mysql`, `mariadb`, `mongodb`, `static` | Additional resource kinds. |
| `hooks:` (top-level) | Global lifecycle hooks. |
| `${secret.*}` (interpolation) | Secret store integration beyond dotenv files. |

Future versions of this specification **MUST NOT** remove or repurpose
any keyword defined in `v0`. They **MAY** extend resource kinds with
new optional fields under existing keywords.
