# Instances: naming, ownership, state and platforms

For a reader-oriented summary of what L1 isolates, see the
[explanation page](../book/src/explanation/instances.md).

This note settles the decisions that every ticket of v0.7.0 "Instances and Fork" depends on
(#363 to #368). An instance is one running copy of a stack. The primary instance is the one
`lightshuttle up` has always started; a fork is a further instance of the same manifest, started
by `lightshuttle fork` with a key and, from L3 on, a copy of the data. Two forks of one manifest,
one per worktree, must run side by side without sharing a network, a container, a host port, a
volume or a state file, and the primary instance must not change by a single character.

Each section gives the option kept, the options rejected and why. The implementation lands lot by
lot: isolation (#363), supervisor and token (#364), data (#365), seed (#366), MCP (#367),
Postgres cloner (#368).

## Vocabulary

| Term | Code identifier | Meaning |
| --- | --- | --- |
| Instance | `Instance` | One running copy of a stack. |
| Instance key | `InstanceKey` | Identifies a fork. The primary instance has none. |
| Primary instance | `Instance::Primary` | The instance without a key, named as before 0.7.0. |
| Effective name | `InstanceScope::effective_name` | The name that replaces the project name in every runtime name. |
| Fork | `fork` | Creating an instance from a data source. |
| Supervisor | `Supervisor` | The detached process that keeps an instance alive in the background. |

## 1. Effective name

**Kept: `<project>.<key>`, joined with a dot.**

Project and resource names match `^[a-z][a-z0-9_-]{0,31}$`
(`crates/lightshuttle-manifest/src/validate.rs`). The dot can never appear in them, so the join is
reversible and no project can collide with a fork of another project. This is the reasoning 0.6.1
already applied to managed volumes (`lightshuttle.<project>.<resource>.data`, #482). The primary
instance keeps its project name as its effective name.

The instance key is a lowercase DNS label of at most 32 characters,
`^[a-z0-9]([a-z0-9-]{0,30}[a-z0-9])?$`. Without `--instance`, it is derived from the worktree: the
slug of the current branch, a dash, and six hex characters of a hash of the worktree's absolute
path. A detached HEAD uses the slug `detached`. Outside a Git repository, the slug is the name of
the manifest's directory. The slug is truncated so the whole key stays within 32 characters. The
hash is the FNV-1a already used by `DnsName`, never `DefaultHasher`, whose output is not stable
across Rust releases; it is taken over the canonicalised path (symlinks resolved, `\\?\` prefix
removed, lowercased on Windows) so one worktree always yields one key. `InstanceKey::derive` takes a
`CanonicalWorktree`, which can only be built by resolving the path on the filesystem, so no command
can hash another spelling of it. A key given with `--instance` must match the same pattern.

| Object | Primary instance (unchanged) | Fork `feat-x-a1b2c3` of project `shop` |
| --- | --- | --- |
| Container | `shop_api` | `shop.feat-x-a1b2c3_api` |
| Network | `lightshuttle-shop` | `lightshuttle-` plus `DnsName::from_manifest_name("shop.feat-x-a1b2c3")` |
| Managed data volume | `lightshuttle.shop.db.data` | `lightshuttle.shop.feat-x-a1b2c3.db.data` |
| Named volume `cache` | `cache` | `lightshuttle-vol.shop.feat-x-a1b2c3.cache` |
| Locally built image | `lightshuttle/shop_api:dev` | `lightshuttle/shop.feat-x-a1b2c3_api:dev` |
| Network alias | `api` | `api` (each instance has its own network) |
| Host given to dependants | `api` (was `shop_api` before 0.7.0) | `api` |

Notes on the table:

- The network name already goes through `DnsName::from_manifest_name`. A name holding a dot is not
  a DNS label, so it takes the hashed form, bounded to 63 characters, with a hash suffix computed
  from the original name. As `dns_name.rs` itself states, a hashed form is not airtight: a primary
  project literally named like the hashed form of a fork could match it. That takes a deliberate
  effort, and the network ownership check refuses a network whose labels name another project.
- Every name in the table is valid for Docker: container and volume names allow
  `[a-zA-Z0-9][a-zA-Z0-9_.-]`, and the image reference grammar accepts `.` and `_` as separators
  inside a lowercase path component.
- A named volume chosen by the user is copied, not shared, in a fork (L3). Its fork name starts
  with `lightshuttle-vol.`, a prefix no managed data volume (`lightshuttle.`) can start with,
  whatever the resource and volume names.
- In a fork, every fixed host port is set to 0 and Docker assigns one; the real port is read back
  after startup. `dashboard.port` and the ports of the injected telemetry collector follow the
  same rule. The primary instance keeps its fixed ports.

**Host names come from the network alias, in every instance.** Before 0.7.0, the `host` output of
a resource (`${resources.db.host}` and the `url` built from it) and the endpoint of the injected
telemetry collector use the container name, `<project>_<resource>` and
`<project>_lightshuttle_otel` (`crates/lightshuttle-spec/src/spec.rs`,
`crates/lightshuttle-otel/src/config.rs`). In a fork, that would give `shop.feat-x-a1b2c3_db`: a
host name with a dot, which strict clients read as a domain, and a second DNS label that can exceed
63 characters. From 0.7.0, `host` is the resource name, the network alias every container already
carries, and the collector keeps the alias `lightshuttle_otel`, which its container already
carries. Each instance has its own network, so the alias is unique where it resolves, and a
dependant sees the same host in every fork. The container name stays `<effective name>_<resource>`; it no longer serves as a host name. The value
of `host` therefore changes for the primary instance too (`db` instead of `shop_db`). Connections
behave the same; a test or script that compares the literal string has to follow, and the release
notes say so.

The ownership guard stays as a second line of defence: before any forced removal, the runtime
reads the labels of the existing container or volume and refuses, with a diagnostic, when they
name another project or instance. It also covers the older ambiguity of the underscore
(project `a_b` with resource `c` against project `a` with resource `b_c`).

The effective name does not tell apart two forks given the same `--instance` key from two
directories. They would own the same objects while each keeps its own supervisor lock, so the
runtime also compares `lightshuttle.worktree` before it uses an existing network, container or
managed volume of a fork, and refuses one started from another directory. The network name is
unique on the daemon, which settles two simultaneous starts. A fork made only of native processes
has nothing on the daemon to compare.

**Rejected:**

- *`<project>--<key>` plus the ownership guard.* `a--b` is a legal project name, so project
  `shop--feat-x` and fork `feat-x` of `shop` collide. The guard detects the collision and refuses
  to start; it does not prevent it. It would also leave two separator conventions in the product.
- *Forbidding `--` in project names.* Safe by construction, but it breaks existing manifests and
  changes validation right before the manifest freeze (#179).
- *A hashed effective name.* Unambiguous and bounded, but `docker ps` no longer tells which branch
  a container belongs to.
- *The container name as host name, with a shorter key.* Nothing changes for the primary instance,
  but the dot stays in the host name and a truncated key reads worse.
- *The alias for forks only.* The primary keeps `shop_db` to the byte, at the price of two host
  name rules, and an application that behaves differently in a fork and in the primary instance.

## 2. Recognising the primary instance

**Kept: the project label of a fork carries its effective name.**

| Label | Primary instance (unchanged) | Fork |
| --- | --- | --- |
| `lightshuttle.project` | `shop` | `shop.feat-x-a1b2c3` |
| `lightshuttle.stack` | absent | `shop` |
| `lightshuttle.instance` | absent | `feat-x-a1b2c3` |
| `lightshuttle.worktree` | absent | absolute path of the manifest directory |

Every listing and teardown filters on `lightshuttle.project` today: containers in
`DockerRuntime::list_managed`, volumes, the network ownership check
(`crates/lightshuttle-runtime/src/docker.rs`) and the volume ownership check
(`crates/lightshuttle-runtime/src/managed_volume.rs`). The label is written at creation of the
network, the containers and the managed volumes; those writers receive the effective name. With this labelling, those filters keep working
unchanged and a filter written for the primary instance cannot match a fork. The defect the
milestone has to prevent, `down` on the primary instance destroying every fork, becomes impossible
by construction, including in a code path nobody thought of.

`ps --instances` and `gc` list a whole stack with two queries: `lightshuttle.project=<project>`
for the primary instance and `lightshuttle.stack=<project>` for the forks.

What this costs: for a fork, `lightshuttle.project` no longer means "the project name of the
manifest". An external tool filtering on `lightshuttle.project=shop` sees the primary instance
only, which is the expected behaviour for anything written before 0.7.0.

**Rejected:**

- *Primary recognised by the absence of `lightshuttle.instance`.* Docker label filters cannot
  express absence, so every listing has to filter client side. Missing a single one of the
  listing sites brings back the destructive `down`, and only a regression test would notice.
- *An explicit `lightshuttle.instance=primary`.* Server-side filtering works for new containers,
  but containers and volumes created by 0.6.x lack the label, so the absence filter stays for the
  migration anyway. It also changes the primary instance and reserves a key a branch could take.

## 3. Control plane token

**Kept: a bearer token for every instance, primary included, exchanged for a cookie in the
browser.**

- At each supervisor start, 32 random bytes encoded in base64url are written to the instance's
  `token` file (section 4). The file is created with mode `0600` on Unix and with an ACL granting
  access to the owner only on Windows. A new start replaces the token, so a leaked token dies with
  the instance.
- Every API route and WebSocket requires either `Authorization: Bearer <token>` or the session
  cookie. The comparison is constant time. The `Host` and `Origin` checks described in
  [the security model](../book/src/explanation/security.md) stay in place.
- `up` and `fork` print the dashboard URL with `?token=<token>`. On that first request, the
  server sets a cookie (`HttpOnly`, `SameSite=Strict`, `Path=/`) and answers `303 See Other` to
  the same URL without the query, so the token does not stay in the address bar.
- Cookies are scoped by host, not by port: every instance on `127.0.0.1` shares one cookie jar.
  The cookie name therefore carries a short hash of the effective name, so opening a second
  dashboard does not log the first one out.
- The CLI (`restart`, `logs`, `down --instance`) and the MCP server read the token file.

This replaces the "no authentication" stance the threat model has documented since #217. The
browser threats were already handled by the `Host`, `Origin` and `Sec-Fetch-Site` checks; the
token covers what they cannot: another account on a shared machine, and an agent in one worktree
driving another worktree's instance by mistake, which is the main use case of the milestone.

What this costs: a script that calls the primary instance's API directly must now send the token.
The 0.7.0 release notes say how. The token appears once in the browser history.

**Rejected:**

- *A token for forks only.* No change for existing users, but two modes in the code and the tests,
  and the primary instance stays open to other accounts and to a misdirected agent.
- *Bearer header only, no cookie.* The simplest server, and never a token in a URL, but the
  browser dashboard would need a form to paste the token into, which breaks one-click opening.

## 4. Local state layout

**Kept: one directory per instance, `<manifest directory>/.lightshuttle/<effective name>/`.**

| File | Before 0.7.0 | From 0.7.0 |
| --- | --- | --- |
| Process registry | `.lightshuttle/<project>/processes.json` | `.lightshuttle/<effective name>/processes.json` |
| Supervisor lock | `.lightshuttle/<project>/up.lock` | `.lightshuttle/<effective name>/up.lock` |
| Generated secrets | `.lightshuttle/<project>/generated-secrets.json` | `.lightshuttle/<effective name>/generated-secrets.json` |
| Control plane URL | `.lightshuttle/control.url` in the **current directory** | `.lightshuttle/<effective name>/control.url` |
| Token | none | `.lightshuttle/<effective name>/token` |
| Supervisor log | none | `.lightshuttle/<effective name>/supervisor.log` |

The primary instance's effective name is its project name, so every existing path stays where it
is, except `control.url`. That file is transient runtime state: it moves next to the others with
no data migration, and the release notes mention it. Every command now anchors it on the
manifest directory, like the rest of the state, instead of the current directory: `restart` run
with `-f` pointing elsewhere finds the instance that manifest started. The directory keeps the `.gitignore` that
0.6.1 writes on creation. Generated secrets are per instance (#464); a fork from `live` or from a
snapshot inherits the source's generated secrets, because the copied data was initialised with
them.

**Which instance a command targets.** `up` always starts the primary instance and `fork` always
starts a keyed one. `down`, `logs`, `restart` and `ps` target the primary instance without
`--instance`, as they do today, so a bare `down` never stops a fork by surprise. `--instance`
without a value targets the key derived from the current worktree; `--instance <key>` targets that
key. `ps --instances` lists the primary instance and every fork of the stack. The MCP server always
passes the key explicitly.

**Finding an instance from another worktree.** Each worktree is a separate checkout, so it has its
own `.lightshuttle/`. For a key whose state is not in the current worktree, and in
`ps --instances`, the CLI queries Docker for `lightshuttle.stack=<project>` and reads
`lightshuttle.worktree` to locate the instance's state directory. Docker is the registry; there is
no index to keep in sync. When the label points to a directory that no longer exists, the command
reports the instance as orphaned and names `gc`.

What this costs: a fork that is stopped and has no container left cannot be found from another
worktree. It can still be found from its own, and `gc` has nothing to collect for it.

**Rejected:**

- *`.lightshuttle/instances/<key>/` for forks only.* Nothing existing moves, but two path schemes
  to maintain, and `control.url` keeps living in the current directory.
- *A central registry in the user's state directory.* Complete discovery, including stopped
  instances, but one more piece of state that goes stale as soon as a worktree is deleted by hand.

## 5. Shape of `seed:`

**Kept: a `seed:` object inside the configuration of the resource kind.**

```yaml
resources:
  db:
    postgres:
      version: "16"
      seed:
        files: ["./seed/schema.sql", "./seed/data.sql"]
        command: ["sh", "-c", "for f in /lightshuttle/seed/*.sql; do psql -U postgres -f \"$f\"; done"]
```

- The field lives where `depends_on` already lives: in the kind configuration (`kind.depends_on()`
  in `crates/lightshuttle-manifest/src/validate.rs`). The custom `Deserialize` of `ResourceKind`,
  which accepts exactly one key per resource, does not change.
- It is an object, never a bare string, so it can grow before and after the manifest freeze
  without changing type. `files` are mounted read-only under `/lightshuttle/seed/` in the
  resource's container; `command` runs once in that container, after the resource is healthy.
- It only takes effect on `fork --from seed`. The primary instance never mounts or runs it.
- It opens on `postgres` and `redis` in L4, then on each kind that holds data when it needs it
  (`container`, `dockerfile`, then `mysql`, `mariadb` and `mongodb` with #168 and #169). It does
  not apply to `process`, which has no container to run in.
- The exact fields are settled when L4 is planned; the placement and the object form are settled
  here, before #179 freezes the manifest.

Every resource config uses `deny_unknown_fields`, so a 0.6.x binary rejects a manifest that uses
`seed:`. This holds for any new field and is accepted before 1.0. The JSON Schema and the
generated reference say which version introduced the field.

**Rejected:**

- *`seed:` as a sibling of the kind key.* Valid for every kind at once, but it rewrites the
  `Deserialize` of `ResourceKind` and creates a second home for common fields, against
  `depends_on`, right before the freeze.
- *A top-level `seeds:` section.* Leaves resources untouched, but detaches the seed from its
  resource, adds a cross-reference to validate and one more section to freeze.

## 6. Platforms

### Detached supervisor

`fork` and the new `up --detach` (#461; `--detach` exists today on `restart` only) relaunch the
current binary with a hidden `__supervise` subcommand, with
stdin closed and stdout and stderr sent to `supervisor.log`. The launcher relays that log, returns
once the lock records that the stack has started, and prints the dashboard address itself so that
the log never holds the token.

- **Unix (Linux, macOS):** the child calls `setsid` and leads a new session, so closing the
  terminal does not send it `SIGHUP`. `down` asks the control plane first, then falls back to
  signals and to label-based cleanup when the supervisor is dead.
- **Windows:** the child is created with `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP |
  CREATE_BREAKAWAY_FROM_JOB`. The hidden console replaces the `DETACHED_PROCESS` first planned:
  native processes inherit it, where without a console each would open a window. Breaking away lets the instance outlive a terminal that wraps its
  processes in a job object. When the job forbids breakaway (`ERROR_ACCESS_DENIED`), the launch is
  retried without the flag and a warning says the instance stops with the job. Windows has no
  signal to send a detached process, so stopping goes through the control plane only; a dead
  supervisor is cleaned up by labels.
- **Liveness:** the supervisor lock records the pid, as it does since 0.6.0. `ps --instances`
  shows `orphaned` when the supervisor is dead and containers still run.

### Copying data

Data is copied by a utility container, pinned by digest, that mounts the source volume read-only
and the target volume and runs `cp -a --reflink=auto`. The copy happens on the Docker host, not on
the developer's file system, so what matters is the file system behind Docker's volume storage:

| Docker host | Volume storage | Copy |
| --- | --- | --- |
| Linux engine on Btrfs, or XFS formatted with `reflink=1` | supports reflink | copy on write, near constant time |
| Linux engine on ext4 | no reflink | full copy, proportional to size |
| Docker Desktop on macOS and Windows | ext4 inside the Desktop virtual machine | full copy, proportional to size |

`--reflink=auto` falls back to a full copy silently, so the same command serves every row. The
full copy is acceptable for development databases; the L6 benchmark measures it on a 100 MB
Postgres volume.

**Rejected:** copying through the host file system (two transfers across the Docker Desktop
virtual machine boundary), and a Windows service for the supervisor (administrator rights and an
install step for a development tool).

## Left to the lots

These questions do not change the decisions above; each is settled when its lot is planned.

- **L1 (#363):** how host port 0 reaches `${resources.<name>.port}`, `process` resources and the
  collector endpoint injected into processes (read back after start, dependants started after the
  read), and how the host port conflict check treats a port set to 0. Whether a project made only
  of `process` resources, which needs no Docker daemon, isolates its state and ports only.
- **L2 (#364):** how the owner-only ACL of the token file is set on Windows (a dependency or a
  system call, decided with its cost), and the hash and length in the cookie name, stable across
  restarts of one instance.
- **L4 (#366):** when `files` are resolved and validated (relative to the manifest directory, with
  the same host path checks as volumes), and the exit status and teardown when `command` fails.

## Consequences for the tickets

- **#363 (isolation):** names and labels follow sections 1 and 2. The primary instance is
  recognised by its project label, not by the absence of `lightshuttle.instance`. Instance files
  live under `.lightshuttle/<effective name>/`. The `host` output and the collector endpoint move to
  network aliases, for the primary instance too.
- **#364 (fork and supervisor):** the token covers every instance, including the primary one, and
  the dashboard takes it through the cookie exchange of section 3. `control.url` moves.
- **#366 (seed):** the field is an object inside the kind configuration, as in section 5.
