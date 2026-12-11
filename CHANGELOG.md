# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- _Items in flight will be listed here until the next release._

## [0.6.1] - 2026-12-11

### Changed
- The data volume of a `postgres` or `redis` resource with no `volume` (or `volume: true`) is now a named volume, `lightshuttle_<project>_<resource>_data`, instead of an anonymous one. Data now survives `lightshuttle down` and is attached again by the next `up` (#450). Behaviour change: a stack that relied on a fresh database after `down` must run `lightshuttle down --volumes`. Migration: the anonymous volumes of 0.6.0 are not reused, so the first `up` after the upgrade starts from an empty database; remove the leftovers with `docker volume prune`. Exports follow: the default volume is a Compose named volume and a Kubernetes/Helm PersistentVolumeClaim instead of an anonymous volume or `emptyDir`.

### Fixed
- `lightshuttle down` no longer fails when the supervisor of the same project removes a container at the same time: a container the daemon reports as missing (404) or as already being removed (409) now counts as removed, so `down` exits 0 and `down --volumes` goes on to discard the managed volumes. The same applies to the removal a start performs before creating a container. Networks and volumes are unchanged: a refusal there still fails (#477).
- `lightshuttle up` no longer leaves a native process running when SIGINT or SIGTERM arrives while that process is being started: the cancelled startup is now waited for before the teardown, so the process it just created is stopped with the rest of the stack instead of being orphaned (#476). Seen on macOS, where starting a process takes longest. A process still recorded for the project after the stack stopped is now stopped before `up` exits, and named in a warning.
- A `.dockerignore` that lists the Dockerfile (or itself) no longer breaks `dockerfile` resources: both files are always sent to the builder, as `docker build` does, and a Dockerfile missing from the context is reported by name before the build starts (#435).
- Two `lightshuttle up` processes on one Docker daemon no longer collide on the BuildKit session: the session id now includes the process id and its start time (#436).
- An image already present in the local store is used as is; the registry is contacted only when it is absent. A locally built, unpublished tag now starts, and `up` works offline when every image is cached. A mutable tag already present is no longer refreshed on `up`: run `docker pull` to update it (#449).
- `lightshuttle secrets check` and the preflight of `up` now report every `${env.*}` reference the runtime resolves, not only those in `env`, `secrets`, `command` and the managed credentials: `image`, `entrypoint`, `working_dir`, healthcheck commands and the `dockerfile` build inputs (`context`, `dockerfile`, `build_args`, `target`) are covered. One list of fields now serves both the interpolation and the preflight, and a test fails when a new field is added without being scanned or explicitly excluded (#452).
- The `.env` parser now follows one documented grammar (#453). Escaped quotes in a double-quoted value are read (`A="p\"ss"`), single-quoted values are literal, and a quoted value may span several lines, so a PEM key loads. An unterminated quote, or any content after the closing quote, is now an error instead of a silently truncated value. An inline comment starts at a `#` that is the first character of the value or follows a space or a tab, outside quotes. A syntax error names the file and the line and never echoes the content of the line, which could be a secret. The accepted grammar is written in the secrets how-to.
- Containers are removed together with their anonymous volumes, so an `up`/`down` cycle no longer leaves a dangling volume behind (#450).
- A `postgres` resource without `password` now keeps the password the supervisor drew for the run: a restart or an on-demand start no longer redraws it, so dependents still running keep authenticating (#447). When the resource keeps its data in a named or bind volume, the generated password is also remembered across `up` in `.lightshuttle/<project>/generated-secrets.json` (owner-only permissions on Unix, inherited folder permissions on Windows), so an existing data directory no longer rejects a freshly drawn password. The value is never logged.
- `lightshuttle up` installs its signal handlers before anything starts. Ctrl-C or SIGTERM during a pull, a build or a health wait now cancels the startup and tears the project down (containers, network, native processes, `.lightshuttle/control.url`) instead of killing the supervisor and leaving them behind. A second SIGINT or SIGTERM during the teardown stops what is left immediately with no grace, as `manifest-v0.md` requires (#442).
- `LifecycleManager::stop_all` closes admission first, so a start, stop or restart requested once shutdown has begun is refused (HTTP 409 `resource is stopping`), then waits for the operations already in flight, bounded by the grace, and removes what they started. Every resource ends with a terminal status: a stop that failed is published `Failed`, never left `Running`, and a resource that never started is published `Stopped` (#448).
- On a Linux engine other than Docker Desktop, a container now reaches a `process` resource of its project: `host.docker.internal` resolves to the project network gateway the process listens on, instead of the default bridge gateway (#472).
- `lightshuttle up` now holds one lock per project (`.lightshuttle/<project>/up.lock`, next to the process registry). A second `up` of the same project exits with an error naming the live supervisor (process number and dashboard address) and changes nothing on disk, instead of starting a second copy of every process and overwriting the first one's records. A lock whose supervisor died is detected as stale, by process number and start time so a recycled number is never mistaken for it, and taken over (#443).
- `lightshuttle up` now reclaims the recorded processes of a dead supervisor before it starts anything, as `manifest-v0.md` already stated; until now only `down` did, so a surviving process kept its port and the new one failed against it (#443).
- `.lightshuttle/control.url` is now only removed by the supervisor that wrote it, so the first of two supervisors to exit no longer deletes the discovery file of the other (#443).

### Added
- `lightshuttle down --volumes` (`-v`) deletes the data volumes LightShuttle created for the project's managed resources, and the generated passwords remembered for those resources in `.lightshuttle/<project>/generated-secrets.json`; the passwords of resources whose data lives in a volume that was not deleted (a named or bind volume of your own) are kept. `DockerRuntime::list_managed_volumes`, `DockerRuntime::remove_volume`, `HostRuntime::discard_managed_volumes`, `FileGeneratedSecretStore::erase`, `FileGeneratedSecretStore::erase_resources` and `resources_of_managed_volumes` are additive.
- `lightshuttle_spec::MANAGED_VOLUME_PREFIX`, the prefix (`lightshuttle_`) of every data volume LightShuttle creates for a managed resource, so a tool can tell those volumes from its own.
- `GeneratedSecretStore`, `InMemoryGeneratedSecretStore` and `FileGeneratedSecretStore` in `lightshuttle-runtime`, and `LifecycleManager::with_generated_secret_store` to choose where generated passwords are remembered.
- `lightshuttle_runtime::ShutdownListener` and `ShutdownSignal`, `LifecycleManager::run_until_signal_with`, `run_until_signal_borrowing`, `stop_all_hurried`, `close_admission` and `is_admission_closed`. `run_until_signal` and `stop_all` keep their signatures. `MockRuntime` gained `stop_graces` and `hold_stop_of` for tests.
- `lightshuttle_runtime::SupervisorLock`, `SupervisorIdentity`, `SupervisorStatus` and `SupervisorLockError`, the per-project supervisor lock used by `up`. Additive: no existing type changed.

### Documented
- A per-Dockerfile ignore file (`<dockerfile>.dockerignore`) is not honoured: only the root `.dockerignore` applies.
- A resource that declares a healthcheck is now reported healthy only once the daemon reports `healthy`. `DockerRuntime::inspect` used to map a running container whose probe was still `starting` to `Running`, so `wait_healthy` returned at once and the dependents of a `postgres` resource started before `pg_isready` had passed. A container whose probe has not produced a result is now reported as `Starting`; `Running` means running with no probe. `MockRuntime` models the pending state too (#441).

## [0.6.0] - 2026-12-09

### Added
- The OpenAPI description of the control plane is now generated from the handlers (utoipa) into `docs/spec/control-api.openapi.json`, an OpenAPI 3.1 document covering `/healthz`, `/metrics`, the five `/api/resources` routes and the two WebSocket upgrades. `cargo xtask openapi` regenerates it and CI runs `cargo xtask openapi --check`, so it cannot drift from the router. It replaces the hand-written fragment of `control-api.md`, stuck at v0.2.0. The wire types derive `utoipa::ToSchema` behind an optional `openapi` feature of `lightshuttle-manifest`, `lightshuttle-spec` and `lightshuttle-runtime`, so a consumer that does not want it pulls nothing; `lightshuttle_control::openapi()` returns the document (#249).
- `secrets:` manifest map for `container` and `dockerfile` resources, declaring which environment variables are sensitive. Values are injected at runtime exactly like `env:`, but export targets emit a placeholder instead of the resolved value. Declaring the same key under both `env:` and `secrets:` is rejected.
- `ContainerSpec` (`lightshuttle-spec`) gained the `secret_env_keys` field. The struct is `#[non_exhaustive]`, so this is not a breaking change.
- `lightshuttle_spec::Argument`, an `entrypoint`/`command` element that is either a `Literal` value copied verbatim or a `Secret` naming an environment key to look up instead. `lightshuttle_runtime` resolves it against the container's own `env` immediately before `docker create`, and every export target renders a `Secret` in its own reference syntax rather than the value it names.
- `lightshuttle_manifest::canonical` module, holding one parser per normalised grammar the workspace relies on: `ImageReference` for OCI image references, `DnsName` for RFC 1123 labels, `parse_duration` and `to_whole_seconds` for durations, `VolumeMapping` for volume entries, and `encode_userinfo` and `encode_path_segment` for URL components. Downstream crates consume the parsed type instead of splitting or sanitising the string themselves, so each grammar is understood in one place.
- `lightshuttle_export::resolve::namespace_label_for`, which resolves the export namespace as a validated DNS label. `namespace_for` is unchanged and still returns the raw value.
- `ExportArtifacts::ensure_unique_paths`, run by every emitter before returning, so two resources can never write to the same output path.
- Helm `values.yaml` gained a per-service `image.digest` entry, emitted only when the reference is digest pinned. A chart for an ordinary tagged image is unchanged.
- `lightshuttle_runtime::sweep_project`, a public API that stops and removes every container of a project across as many passes as it takes to observe an empty listing, then tears the project network down. It is built from a `ProjectInventory` (project-scoped listing) and a `ResourceRuntime`, bounded and paced by `SweepPolicy`, and reports its outcome as a `SweepReport` of stopped and removed resources plus a list of `SweepFailure`.
- A `process` resource kind, which runs a native program on the developer's machine next to the containers of the stack (#172). `command` is a list handed to no shell and resolved against `PATH`, honouring `PATHEXT` on Windows; a relative `working_dir` is anchored on the manifest directory; `env` is interpolated like a container's; `port` is optional and only needed for another resource to reference the process. The program starts in its own process group and is supervised for as long as `lightshuttle up` runs: any exit, whatever its status, is a failure, since a dependent waits for its antecedent to stand up, not to finish. `down`, `ps` and `restart` cover it as they cover a container.
- Discovery between a `process` and the rest of the stack, rendered from the point of view of whoever reads the reference. A container reaches a process through `${resources.<name>.host}` and `${resources.<name>.port}`, the host being `host.docker.internal`. A process reaches a container or a managed resource through the port it publishes on `127.0.0.1`, and another process at the address processes are bound to. The runtime hands every process that address in `LIGHTSHUTTLE_BIND_ADDRESS`: the loopback on Docker Desktop and in a project holding no container, the project network gateway on a Linux engine, where a container cannot reach the host loopback. A process exposes no `url`. Manifest validation refuses a reference to the address of a process declaring no `port`, and a process depending on a container that publishes no port, naming both resources; a bare `depends_on` on a process without a port is accepted and only waits.
- A project made only of `process` resources needs no container daemon: `up`, `ps` and `down` run without one, and `down` reports that there was no container to stop instead of failing.
- Native processes started by `up` are recorded in `.lightshuttle/<project>/processes.json` next to the manifest, written atomically, so the next `up` or `down` reclaims a process group an aborted `up` left holding its port. A record is matched on the process start time as well as its number, so a number the system recycled to an unrelated program is never stopped.
- `lightshuttle_runtime::HostRuntime`, the runtime the CLI now drives: it routes a container to the Docker daemon, connected on first need only, and a process to `ProcessRuntime`. Alongside it: `ProcessRuntime`, `ProcessRegistry`, `ProcessRecord`, `RecordedProcess`, `RunningProcess`, `ProcessExit`, `ProcessLogBuffer` and `BIND_ADDRESS_VARIABLE`, plus `RuntimeError::is_daemon_unreachable`, which tells a daemon that never answered from one that answered with an error.
- `lightshuttle_spec::ResourceSpec` (a container or a process) and `ProcessSpec`, and `outputs_for_consumer` with `ConsumerKind`, `HOST_GATEWAY_NAME` and `LOOPBACK_ADDRESS`, which render a resource's outputs for the kind of resource reading them. `lightshuttle_manifest` gained `ProcessConfig`, `Manifest::resolve_host_paths` (which also anchors a process `working_dir`; `resolve_host_volume_paths` is kept and deprecated) and the `ManifestError` variants `EmptyProcessCommand`, `InvalidWorkingDirectory`, `ProcessReferenceWithoutPort` and `ProcessDependencyWithoutPublishedPort`.
- Published addresses (#386). The dashboard (index and detail pages), `GET /api/resources`, `GET /api/resources/{name}` and `lightshuttle up` show where each published port of a started resource can be reached from the developer's machine. The API returns `addresses`, an array of `{ "host", "port", "url" }` whose `url` is `null` for a `tcp` address, empty for a resource publishing nothing, and empty for a resource that has not started or has stopped. The dashboard renders an `http` or `https` address as a link opening in a new tab (`rel="noopener noreferrer"`) and any other address as `host:port` text to copy. After the stack is started, `up` prints one aligned table under `Resources ready:`, once. A `process` is shown on the address it listens on, which is the project network gateway on a Linux engine. A link is only ever built from a closed scheme, `localhost` or a parsed IP address and a port, never from raw manifest text.
- Object forms for the scheme of an address: `ports` accepts `{ mapping: "9000:9000", scheme: tcp }` next to the integer and string forms, and `process.port` accepts `{ port: 5000, scheme: tcp }` next to the integer. `scheme` is `http`, `https` or `tcp`; `tcp` shows `host:port` without a link. The scheme is `https` without any declaration when the container port is 443 or 8443, and always `tcp` for `postgres` and `redis`. Exports ignore `scheme`, and `${resources.<name>.port}` still renders the number. An unknown `scheme` is refused naming the resource and the field. A port mapping may now carry a bracketed IPv6 host address, `[::1]:8080:80`.
- `lightshuttle_spec::PublishedAddress` and `published_addresses`, `PortScheme`, and `ProcessSpec::port_scheme`; `lightshuttle_manifest` gained `DetailedPortMapping`, `PortTarget`, `ProcessPort` and `PortScheme`.
- On-demand resources (#387). A container, dockerfile or process resource declared `start: manual` is registered by `lightshuttle up` but left `stopped` until someone starts it, and `StackStarted` no longer waits for it. `postgres` and `redis` are always `automatic`. Manifest validation refuses an `automatic` resource that depends on a `manual` one, directly or through a `${resources.x.*}` reference, naming both resources.
- `POST /api/resources/{name}/start` (with `?cascade=false` to start only the resource and the dependencies it needs) and `POST /api/resources/{name}/stop`, both answering `202` once admitted. A start brings up the stopped dependencies first, each after the health of its own; below the resource it brings up the stopped dependents, only the `automatic` ones when the resource itself is `automatic`. A stop takes the running dependents down first, in reverse dependency order, then the resource, so a dependent never runs without its dependency. The dashboard shows Start, Start only this, Stop and Restart according to the status, a `manual` badge, and reopens the log stream when a resource comes up.
- A resource that ends on its own is followed: a `manual` resource that exits with status 0 becomes `stopped` with `exit_code: 0`, including during the wait for its health; any other end, and any end of an `automatic` resource, is `failed` with the code in `exit_code`. A stop requested through the manager is never read as an end. `GET /api/resources` returns `start` and `exit_code`, and the detail page of the dashboard shows the exit code.
- `lightshuttle down` removes the exited container of a `manual` resource whatever its status.
- Export: a `manual` resource carries `profiles: ["manual"]` in Compose and `replicas: 0` in Kubernetes and Helm. A per-resource `replicas` wins; the per-target `replicas` does not wake a `manual` resource.
- `ResourceRuntime::wait_exit`, which resolves when a resource ends on its own with its exit code, `None` when a signal ended it. Implemented by `ProcessRuntime` (by polling), `DockerRuntime` (through the daemon wait call, which reports a code in every case, so a signal reads as `128 + n`), `HostRuntime` and `MockRuntime` (with `exit_with`, `exit_on_stop` and `fail_stop_on` for tests).
- `LifecyclePlan::dependencies_closure` and `dependents_closure`, `Operation`, `StartScope` and `OperationPermit`.
- `LifecycleHandleError::DependencyNotReady { resource, dependency }`, returned when a restart is requested while a dependency of the resource is stopped or failed. The restart is refused before anything is stopped, and `POST /api/resources/{name}/restart` answers `409` with the body ``{"error":"dependency `<dependency>` is not running","resource":"<name>"}``. The enum is not `#[non_exhaustive]`, so an exhaustive `match` on it needs the new arm.
- How-to guide "Start a resource on demand" in the book.

### Changed
- **Breaking change:** `ContainerRuntime` and `ContainerId` (`lightshuttle-runtime`) are renamed to `ResourceRuntime` and `ResourceId`, since the trait now starts native processes as well as containers. The trait also changes shape: `start` takes a `&ResourceSpec` instead of a `&ContainerSpec`, and implementations must provide the new `process_bind_address`, the address a native process of a project binds to. `ResolvedResource::spec` (`lightshuttle-spec`) is now a `ResourceSpec`. `DockerRuntime` keeps its name, since it does drive a Docker daemon and nothing else.
- **Breaking change:** `ResourceKind` (`lightshuttle-manifest`) gained the `Process` variant, so an exhaustive `match` on it no longer compiles. `RuntimeError` (`lightshuttle-runtime`) and `SpecError` (`lightshuttle-spec`) are now `#[non_exhaustive]`, so a future variant is not a breaking change; a `match` on either needs a wildcard arm.
- Every container `lightshuttle up` starts now carries the extra host `host.docker.internal:host-gateway`. Docker Desktop already resolves that name; on a Linux engine the alias is what lets a container reach a native process of its project.
- `lightshuttle logs` refuses a `process` resource and says where its output is. The supervisor keeps that output in memory, bounded, and never writes it to disk, since a program may print credentials: it is read on the dashboard served by the `lightshuttle up` that started the process.
- Raise the MSRV from Rust 1.88 to 1.94, the August 2026 fleet baseline, also required by sqlx 0.9, and prefer MSRV-compatible dependency versions during Cargo updates.
- `lightshuttle export compose` now writes `${<RESOURCE>_<KEY>}` for every value classified as sensitive, instead of its resolved contents, for example `${DB_POSTGRES_PASSWORD}` for the `POSTGRES_PASSWORD` key of a resource named `db`. A generated `docker-compose.yml` is therefore no longer self contained: supply those variables through the environment or a `.env` file placed next to it, and read the generated file for the exact names. This applies to values derived from other resources, such as a database URL, since those carry credentials. The variable is qualified by the resource so that two resources sharing a key, such as two `postgres` databases, never receive the same value from one project-wide `.env`.
- **Breaking change:** `ContainerSpec::entrypoint` and `ContainerSpec::command` (`lightshuttle-spec`) change type, from `Option<Vec<String>>` to `Option<Vec<Argument>>`; the struct is `#[non_exhaustive]`, but this is a breaking change for any code that read or built either field directly.
- The control plane rejects browser requests whose `Origin` does not match the request `Host`, and requests whose `Host` is not a loopback authority. Binding to loopback does not prevent a hostile local page from reaching the API, so the boundary is enforced on the headers as well. Non-browser clients such as the CLI send neither `Origin` nor Fetch Metadata headers and are unaffected.
- A manifest name that is not already a DNS label now receives a deterministic suffix when it is normalised, so distinct names stay distinct. A name that already is a label is untouched, so ordinary resources keep the identifiers they have. Resources named with an underscore, an uppercase letter or a trailing separator will be renamed on the next export or `up`: re-export the artifacts and expect the corresponding Kubernetes objects and Docker networks to be recreated under their new names.
- Volume mappings of `container` and `dockerfile` resources are no longer interpolated, and any mapping containing `${` is now refused when the manifest is loaded, naming the resource and the mapping (#276). The `..` traversal guard (#118) runs before interpolation, so a source resolved afterwards from `${env.*}` bypassed it. Volumes are also no longer scanned for implicit dependencies. Write volume paths literally.
- **Breaking change:** `PortMapping` (`lightshuttle-manifest`) gained the `Detailed` variant and is now `#[non_exhaustive]`, so an exhaustive `match` on it no longer compiles and needs a wildcard arm. `PortBinding` (`lightshuttle-spec`) gained `scheme`, is now `#[non_exhaustive]` and is built with `PortBinding::new`, so a struct literal outside the crate no longer compiles. `ResourceView` (`lightshuttle-runtime`) gained `addresses`, is now `#[non_exhaustive]` and is built with `ResourceView::new`. `ProcessConfig::port` (`lightshuttle-manifest`) changes type from `Option<u16>` to `Option<ProcessPort>`; `ProcessPort::number` gives the number back.
- **Breaking change:** the lifecycle admission is generalised from restart to any operation (#387). `RestartPermit` is replaced by `OperationPermit`, and `RestartInProgress` by `OperationInProgress` in `LifecycleError` and `LifecycleHandleError`. The `LifecycleHandle` admission methods `try_admit_restart` and `restart_with_permit` are replaced by `try_admit(name, operation)` and `run_with_permit(permit)`; an implementor of the trait must adapt. `PlanNode` gained `start_mode`, and `ResourceView` gained `start` and `exit_code`. `ResourceRuntime` gained the required `wait_exit` method, which every implementor must provide. `lightshuttle_export::resolve::replicas_for` takes the start mode of the resource as a new third argument.
- An operation (restart, start or stop) that overlaps another on the same resource is refused with `409 Conflict` and the body `{"error":"operation already in progress","resource":"<name>"}`, whichever operation holds the resource.
- A restart of a resource that is not running is refused with `409` and `resource is <status>`: starting it is what Start is for. `lightshuttle restart` reports it as `cannot restart <resource>: resource is <status>`.
- A host address in a `ports` entry must be an IP address, refused otherwise when the resource is lowered, naming the address. A host name used to reach the container daemon, which refused it only at start.
- A parse error inside a `resources` entry is now prefixed with the resource name, as in ``resource `web`: ...``, where it used to carry no name at all.
- `lightshuttle export compose` writes an IPv6 host address between brackets in a port mapping.
- `lightshuttle down` now prints each sweep pass as soon as it ends (`pass 2: stopped app`), then a closing summary, instead of printing everything after the last pass. An interrupted `down` keeps what it already reported, and the output stays plain lines when redirected to a file. `lightshuttle_runtime::sweep_project_observed` reports each pass to a callback; `sweep_project` is unchanged (#347).
- **Behavior change:** a `container` or `dockerfile` resource that sets a string `entrypoint` together with a non-empty `command` is now rejected at manifest validation. The string form runs as `sh -c "..."`, where the first extra argument binds to `$0`, so the `command` was silently dropped. Write the `entrypoint` as a list (exec form) instead. Manifests that previously loaded with this combination now fail with an error naming the resource.
- **Breaking change:** `lightshuttle_control::Metrics::install` now returns `Result<Metrics, MetricsInstallError>` instead of panicking when a global recorder is already installed, so a caller must handle the error (#249).

### Fixed
- A manifest is now refused at load when it references `${resources.<name>.url}` of a `process` (a process declares a port, not a protocol, and never exposes a `url`), declares `port: 0` on a `process` in either form (the generated schema now states a minimum of 1), or writes a `${` expression in a `process` `working_dir` (taken literally, so the `..` check on host paths cannot be bypassed by a resolved value). New `ManifestError` variants `ProcessUrlReference` and `InterpolatedWorkingDir`.
- A `process` that had already ended when its health was checked was reported as a failure to stop "the process group led by 0"; it is now reported by resource name and exit status (`RuntimeError::ProcessExited`). `down` now stops every recorded process even when stopping one fails, keeps in the registry only the records it could not stop, and, on a project holding containers while no daemon answers, says the containers were not checked instead of claiming there was none to stop.
- A `postgres` resource declaring no `password` handed its dependents a different password from the one its own container was started with, so `${resources.db.password}`, `${resources.db.url}` and `LSH_DB_*` never authenticated (#395). The password is now drawn once per run and shared by the database and every consumer; a restart draws a new one for the whole run.
- A `ports` entry with an empty host address, such as `":8080:80"`, published the port on every interface of the machine instead of the loopback default, since the container daemon reads an empty host IP as "all interfaces". It is now refused when the resource is lowered (#386).
- A resource name declared twice under `resources` silently kept the last declaration and dropped the first. It is now refused, naming the resource (#386).
- The documentation of the `port` field of `postgres` and `redis` said the runtime picks a random free port when it is unset. The code has always published the default port, `5432` and `6379`; the documentation now says so (#386).
- `lightshuttle export compose` no longer emits a `depends_on` entry naming a resource the same export excludes (#283). A resource disabled through `export.compose.resources.<name>.enabled: false` left every dependent service pointing at a name the file never defines, and `docker compose config` rejected the result (`depends on undefined service`). Such an export is now refused, naming every offending pair of exported service and disabled dependency at once, so the manifest is fixed in one pass by disabling the dependent services too or by dropping the dependency. Kubernetes and Helm emit no `depends_on` and are unaffected.
- Symbolic links in a `dockerfile` build context are no longer dropped (#287). The archive sent to the daemon only held directories and regular files, so `COPY` of a linked file or directory failed with `not found` under LightShuttle while `docker build` succeeded. Links are now archived as links with their target unchanged and are never followed, as `docker build` does: a link to a file or directory inside the context works as a `COPY` source, and a link whose target is outside the context, absolute or missing is kept as a link that the daemon cannot resolve, so no host file is reached through it. `.dockerignore` applies to link paths.
- An export no longer hands `${...}` references to the deployment target verbatim (#308). `lightshuttle export compose` wrote a file `docker compose config` refused (`invalid interpolation format for services.api.image`), `lightshuttle export helm` failed outright on an image such as `example/api:${env.TAG:-1.0}` (`invalid image tag '-1.0}'`), and `lightshuttle export kubernetes` wrote references verbatim without reporting anything, producing a manifest no deploy step would ever substitute. References are now interpreted once per target: a `${resources.*.*}` reference is resolved against the hostname the target reaches the service through (the raw service name for Compose, the DNS-sanitised name for Kubernetes and Helm), and a `${env.*}` reference is rendered in the target's own syntax. Compose emits `${NAME}` and `${NAME:-default}` and escapes a literal `$` to `$$`; Helm publishes each variable under a top-level `variables:` key of `values.yaml`, overridable with `--set variables.NAME=value`; plain Kubernetes freezes every default in place and refuses an export whose variables have none, naming all of them at once. A variable name must match `[A-Za-z_][A-Za-z0-9_]*`, which Compose interpolation and Helm value keys both require.
- A Helm chart whose image reference holds a `${env.*}` variable is now published whole under `image.reference` rather than split into `repository` and `tag` (#308). The split cannot tell a missing tag from a tag that is still a placeholder, and guessing would deploy `latest` without saying so. Such a service loses its separate `repository` and `tag` knob in `values.yaml`.
- `lightshuttle export compose` now emits `working_dir`. The field had no place in the generated service, so a manifest working directory was dropped in silence and the exported stack ran in the image's default directory.
- `lightshuttle down` no longer leaves containers and the project network behind when a `lightshuttle up` is still starting the stack (#338). `down` listed the project's containers once, so a container created by the supervisor right after that listing kept an endpoint on the network and the teardown was rejected. `down` now relists after every pass that removed a container, up to a bounded number of passes, and tears the network down only once a listing comes back empty. Containers still present when the pass budget runs out are reported and make `down` exit with an error.
- Every interpolatable field is now resolved before a resource is started, not just environment values and the command (#276). A `${env.*}` or `${resources.*.*}` reference in an image, entrypoint, working directory, healthcheck or Dockerfile build input previously reached Docker verbatim, so a manifest such as `image: "app:${env.TAG}"` passed `validate` but ran the literal reference. A single canonical field walk now drives both reference scanning (validation, implicit dependency discovery) and substitution, so the set of fields advertised as interpolatable can no longer drift from the set actually resolved, and `entrypoint`, previously omitted from both, is covered. Interpolation happens before the resource is lowered, so the image and healthcheck parsers only ever see fully resolved values. As a consequence, spec-build failures (an invalid image reference, port or volume mapping) now surface when the resource is started rather than when the plan is built; both occur during `lightshuttle up`.- `lightshuttle up` no longer corrupts an image reference served by a registry on a custom port (#290). The reference was split on its first colon, so `registry.example.com:5000/team/api:1.2` was pulled as repository `registry.example.com` with tag `5000/team/api:1.2`, which does not exist.
- The Helm emitter no longer corrupts a digest pinned or ported reference (#278). It split on the last colon, so `alpine@sha256:...` produced repository `alpine@sha256` with the digest payload as its tag, and `registry.example.com:5000/team/api` lost its repository path into the tag. A digest pinned image is now rendered as `repository@digest`.
- A malformed image reference is now reported with the offending resource named, instead of being passed on to the container daemon or written into an artifact.
- Two resource names differing only by their separator no longer overwrite each other's exported artifact (#281). `foo_bar` and `foo-bar` are both valid manifest names and both normalised to `foo-bar`, so Kubernetes and Helm wrote one file for the two and the Helm `values.yaml` dropped one service entirely. Names are now normalised injectively.
- A project name that is not a DNS label no longer produces an invalid Kubernetes namespace (#284). An explicit `export.kubernetes.namespace` that is not a valid namespace is now rejected with a diagnostic rather than silently rewritten, since it is a value the user wrote deliberately.
- Two projects whose names differ only by their separator no longer share a Docker network (#288), which broke the documented one-network-per-project isolation. An existing network is now reused only when it carries this project's `lightshuttle.project` label; a network owned by another project, or carrying no owner at all, is refused with a diagnostic, and `down` never removes one it does not own. Networks created by LightShuttle have always carried that label, so an upgrade is unaffected; a `lightshuttle-<project>` network created by hand must now be removed or labelled.
- `lightshuttle validate` no longer accepts durations that `up` and `export` reject (#279). Validation had its own looser reading, a run of digits and dots followed by a unit, so `.s`, `1..2s` and `..5s` passed validation and failed at lowering. Both stages now share one parser, which is what makes the promise of `validate` true by construction. Those three forms are now reported by `validate` itself.
- A sub-second healthcheck no longer produces a Kubernetes object the API rejects (#285). `interval: 200ms` was lowered with `Duration::as_secs` and floored to `periodSeconds: 0`, while the API requires at least 1. A probe with a period of zero does not fail loudly, it leaves the container permanently unready. Sub-second durations now round up to one second, and `retries: 0` emits `failureThreshold: 1`, the closest value the target can express.
- A duration too large to represent is now reported instead of silently saturating, and a positive duration shorter than one nanosecond is reported instead of becoming zero. Both were consequences of parsing through `f64`; parsing is now integer arithmetic.
- A Windows host path is no longer mistaken for a named volume (#282). A mapping was split on its first colon, so `C:\project\data:/data` resolved to a volume named `C` mounted at `\project\data:/data`: Compose declared a spurious top-level volume, and Kubernetes emitted a claim where a `hostPath` belonged. Drive qualified sources are recognised on every platform, so an export produces the same artifact wherever it runs.
- A volume mapping carrying a third field, such as `./data:/app:ro`, is now rejected with a diagnostic naming it (#300). The extra field used to be folded into the target, so the container mounted at the literal path `/app:ro` and nothing reported it. Mount options remain unsupported; this change is about refusing to guess rather than about adding them.
- The Helm target no longer discards host path and anonymous volumes (#301). Only named volumes were kept, so a chart declaring `./data:/app` mounted nothing at `/app`, and a `postgres` or `redis` resource exported without its data volume. The chart was well formed and passed `helm lint`, so the loss was visible only in a deployed cluster. Helm now represents all three sources exactly as the Kubernetes target does, under the same volume names. Re-export any chart generated by an earlier version: the volumes it should have carried were absent from it.
- Shutdown no longer leaves stopped containers and the project network behind (#289). `stop_all` stopped each container but never removed it, and a stopped container keeps its endpoint on the network, so the following network teardown was rejected and both survived. Containers are now removed (forced, named volumes preserved) in reverse dependency order before the network is torn down, and removal is attempted even for a container whose stop failed, so a single unresponsive container cannot strand the network. `lightshuttle down` gained the same removal step and now also tears down the project network, including when no container remains, so a network orphaned by a hard-killed manager is reclaimed.
- Concurrent restarts of the same resource no longer race and tear down each other's fresh container (#280). The control endpoint spawned an untracked task per POST and `restart_one` held no operation-level lock, so two overlapping restarts could both stop the container, then one recreate it while the other's pre-start cleanup removed that fresh container by name. Restarts are now serialized per resource: the first acquires an exclusive permit for the whole stop-then-start cycle, and a second restart of the same resource while one is in flight is rejected with `409 Conflict` (body `{"error":"operation already in progress","resource":"<name>"}`) instead of being scheduled. Restarts of distinct resources stay independent.
- A foreground `lightshuttle restart <resource>` no longer hangs until its timeout when the restart finishes quickly (#277). The CLI sent the restart POST first and only then opened `/ws/events`, but lifecycle events are broadcast without replay, so a `resource_healthy` or `resource_failed` emitted before the subscription was lost and the command waited the full 90 seconds for an event that had already passed. The CLI now subscribes to the event stream before triggering the restart, so the terminal event can never land in a window with no subscriber. A duplicate restart already in flight is now surfaced as a clear error rather than an "unexpected control plane response", matching the `409 Conflict` introduced in #280. `--detach` still returns as soon as the restart is accepted, without opening the event stream.
- Postgres and Redis connection URLs now percent encode their credentials (#286). A password such as `p@ss` produced `postgres://user:p@ss@host:5432/db`, where the first `@` closes the userinfo and the host becomes `ss@host`. Any reserved character had the same shape: it did not corrupt the value, it moved a boundary of the URL. The structured `user`, `password` and `database` outputs are unchanged and still raw, since they are handed to the service directly. A URL built from ordinary alphanumeric credentials is byte for byte what it was.
- `lightshuttle up` no longer hangs when a resource fails after it started and another one waits for it. A dependent now fails, naming that dependency, as soon as the dependency fails its health check or ends before it is healthy, instead of waiting for outputs that never come; a restart or an on-demand start behaves the same. A resource that ends before it is healthy no longer shows the addresses it had published, while one whose health check merely times out and still runs keeps them, so a sick service stays reachable for debugging.
- The default `redis` healthcheck now fails when the server does not answer `PONG` (#348). `redis-cli ping` exits 0 on `NOAUTH`, so a password-protected Redis was reported healthy while refusing every command. The probe is now `redis-cli ping | grep -q PONG`, and a password reaches it through a `REDISCLI_AUTH` environment key, classified secret and exported as a reference like `REDIS_PASSWORD`, so no credential appears in the probe arguments or in clear in any export.
- The lifecycle plan now orders independent resources by ascending name, as its comment always said. The ready queue was sorted ascending but consumed from the end, so they came out in reverse alphabetical order.
- The Helm export now quotes volume mount paths, host paths and healthcheck probe arguments, so a value with `#`, `*`, quotes, `{{` or several lines no longer breaks the chart or injects YAML structure.
- Two `postgres` (or two `redis`) resources no longer collide on the same host port. A resource without `port` now gets the first free host port from its default (5432 or 6379), in declaration order, skipping every port declared explicitly. Two resources that declare the same host port are refused at parse time.
- The `port` of a `postgres` or `redis` resource is now the host port only, published toward the fixed container port (5432 or 6379). Setting `port` used to break the connection, because the service kept listening on its default port inside the container. A container dependent receives the container port, a native process receives the host port, and the Compose export renders `127.0.0.1:<host>:<container>`.
- A resource now gets as long as its healthcheck needs to become healthy: `start_period + retries * (interval + timeout)`, never less than 60 seconds. The declared healthcheck used to be ignored in favour of a fixed 60 seconds.
- A subscriber of `/ws/events` that falls behind is closed at the first lag with code `1013` and the reason `subscriber lagged; reconnect`, instead of staying connected with a stream that lost events (#211).
- The page of a resource no longer needs an inline script: the log stream script is served as `/_assets/resource.js` (#212).
- The runtime locks recover from a poisoned mutex instead of panicking. A thread that panicked while holding a lock used to make every later access panic too; the plain values kept behind these locks stay consistent, so they are read back as they were left (#249).

### Security
- A managed `redis` resource's password no longer reaches an exported Compose, Kubernetes or Helm artifact in clear text. Redaction only ever looked at environment key names, but `spec_redis` wrote the password straight into the container's `command` as `--requirepass <value>`, a channel no export target inspected. The password now travels through a `REDIS_PASSWORD` environment key, classified as a secret like any other, and the command carries a reference to that key instead: `$(REDIS_PASSWORD)` on Kubernetes and Helm, `${<RESOURCE>_REDIS_PASSWORD}` on Compose. A `redis` resource with no password still gets no `--requirepass` flag and no `REDIS_PASSWORD` key. The value still becomes a plain process argument when the container starts, so it remains readable by anyone who can see that process (a `ps` inside the container or on the machine running it, `docker inspect`, the Kubernetes node); the exported files, the pod spec served by the cluster API and the repository stay clean. Two secret keys whose Compose variable names collide, across resources or within one, are refused at export.
- A credential now travels with the value rather than with the key name (#308). An environment key that receives a `${resources.<name>.password}` or `${resources.<name>.url}` reference is classified as a secret on every export target, whatever the key is called: Compose writes `${KEY}`, Kubernetes and Helm write `'***'` in their `Secret`. A key such as `DATABASE_URL` matches none of the name markers below, so before this change the database password reached the exported artifact in clear text as soon as the reference was resolved. The same reference outside an environment value, in an image, an argv element, a working directory or a healthcheck, has nowhere safe to hide and is now refused with the resource, the field and the reference named.
- A literal `{{` reaching a Helm value rendered through `tpl` is escaped to `{{ "{{" }}`, which Go renders back to a literal `{{`. `values.yaml` is data and Helm does not template it, so a value is passed through `tpl` only for a service that actually carries a deployment variable: a chart that gains nothing from it does not pay its injection surface either. The Helm `workingDir` field, previously written unquoted and unescaped unlike the argv arrays next to it, goes through the same escape.
- Values declared under `secrets:` are no longer written into exported Compose, Kubernetes or Helm artifacts. The previous key-name heuristic is kept as a safety net, so a key such as `DB_PASSWORD` stays redacted even when it is not declared, but a name that carries no marker, such as `DATABASE_URL`, was previously exported in clear text.
- The reusable `ai-review` workflow is pinned by commit SHA instead of a moving branch reference. A reusable workflow referenced by branch executes whatever that branch contains, in a job that receives repository secrets.
- A relative host volume `src` that escapes the manifest directory through a `..` component is now rejected instead of being emitted verbatim (#118). The traversal check was present but its result was returned as `None`, which the caller treated as "leave the mapping unchanged", so a mapping such as `./foo/../../etc/passwd:/etc/passwd` survived into the exported Compose or Kubernetes `hostPath`. Anyone who controlled a manifest could mount an arbitrary host path into a container. The rejection is now a propagated `ManifestError::InvalidVolumePath`, so `resolve_host_volume_paths` fails loudly, and `ManifestError` is `#[non_exhaustive]` so future variants stay non breaking.
- The control plane caps the websockets open at once, `/ws/logs/{name}` and `/ws/events` together, at 64 by default. A request over the cap gets a `503` with `{"error":"too many websocket connections"}` before any upgrade. Embedders change the cap with `ControlState::with_websocket_limit` (#211).
- The content security policy of the dashboard is now `script-src 'self'`, without `'unsafe-inline'` (#212).
- The body of a `500` and the close reason of a failed `/ws/logs` stream carry a fixed message per kind of failure instead of the runtime error text, which could hold host paths and daemon output. The full error and its causes go to the `lightshuttle up` log (#213).
- The security model of the control plane is documented: loopback only, no authentication, remote access through an SSH tunnel or an authenticated reverse proxy, and symbolic links not resolved in host paths (#217). The supported versions of `SECURITY.md` now read `0.6.x`.

## [0.5.0] - 2026-07-16

### Added
- `entrypoint` manifest field for `container` and `dockerfile` resources, overriding the image `ENTRYPOINT` independently of `command` (#259): setting `entrypoint` discards the image `CMD`, so `command` must be set as well to supply arguments.

### Changed
- `ContainerSpec` (`lightshuttle-spec`), `ContainerConfig` and `DockerfileConfig` (`lightshuttle-manifest`) gained the `entrypoint` field. These are public structs with public fields and no `#[non_exhaustive]`, so this is a breaking change for any struct-literal construction of these types downstream. The workspace is bumped to 0.5.0 accordingly.
- All three structs are now `#[non_exhaustive]` and gain a `new` constructor for their required fields. Downstream code constructs them via `new(...)` plus field assignment instead of a struct literal; future field additions are no longer a breaking change.

### Fixed
- The Helm emitter no longer drops the resolved `command`: it was silently lost, for example a redis `--requirepass` value (#261).
- The Kubernetes emitter and the Helm emitter no longer write the resolved `command` into the `command` field. In Kubernetes and Helm, `command` is the entrypoint, not the argument list: writing the resolved `command` there replaced the image entrypoint, so `lightshuttle up` and `lightshuttle export kubernetes`/`export helm` produced different containers. Previously exported Kubernetes manifests and Helm charts put the command in the wrong field: re-export them (#262).

## [0.4.0] - 2026-06-03

_See diff against the previous tag for details._

## [0.3.1] - 2026-06-02

_See diff against the previous tag for details._

## [0.3.0] - 2026-06-02

Production Export release. Adds the `export:` manifest section and the `lightshuttle export <target>` command, which transpiles a manifest to Docker Compose, plain Kubernetes manifests or a Helm chart. Ships two new published crates, a full offline validation CI job and a round of documentation harmonisation.

### Added

- New crate `lightshuttle-spec` (#105): extracts `ContainerSpec`, `from_resource` resolution and `SpecError` from `lightshuttle-runtime` into a dedicated, dependency-light crate, enabling downstream consumers (the export crate) to perform lowering without pulling in the full runtime.
- New crate `lightshuttle-export` (#87): manifest-to-artifact transpilation pipeline.
  - `lower()` converts a resolved manifest to a target-neutral `ExportModel` (reuses `from_resource` from `lightshuttle-spec`, zero drift).
  - `Emitter` trait with three implementations: Compose, Kubernetes and Helm.
  - `resolve` module: six pure helper functions shared across emitters (port defaults, image tags, DNS-1123 normalisation, healthcheck command extraction, volume mount classification, secret heuristic).
  - Secret heuristic: environment variable names containing `PASSWORD`, `PASSWD`, `SECRET`, `TOKEN` or `KEY` are classified as `Secret` in Kubernetes and Helm output.
- `export:` typed manifest section with per-target overrides for Compose, Kubernetes and Helm (#86).
- `lightshuttle export <target> [--output <dir>] [--force]` CLI command (#88): guards against overwriting a non-empty output directory without `--force`, prints a summary of emitted files.
- Docker Compose emitter (#89): emits a `docker-compose.yml` with typed service model, `depends_on: condition: service_healthy`, top-level named volumes and loopback port bindings by default.
- Kubernetes manifests emitter (#90): emits `Deployment`, `Service`, `ConfigMap`, `Secret` and `PersistentVolumeClaim` resources plus a `namespace.yaml`; maps healthcheck probes to liveness/readiness probes; DNS-1123 name normalisation.
- Helm chart emitter (#91): emits `Chart.yaml`, `values.yaml` and per-resource `templates/*.yaml`; parametrised via `index .Values.services`; full parity with the Kubernetes emitter.
- External validation CI job `validate-export` (#92): probes tool availability with `--help` before running; validates Compose output with `docker compose config`, Kubernetes with `kubeconform` and Helm with `helm lint`; non-blocking, runs offline.

### Fixed

- Relative host volume paths (e.g. `./data:/var/lib/data`) are now resolved to absolute paths at manifest load time via `Manifest::resolve_host_volume_paths(base_dir)`, so emitted artefacts are portable across working directories (#107).

### Documentation

- `docs/spec/export.md`: `export:` section schema, target matrix and per-target mapping rules (Compose, Kubernetes, Helm), cross-cutting rules (secret heuristic, DNS-1123 names, built images, reproducibility).
- `docs/tutorial/export.md`: end-to-end walkthrough of `lightshuttle export` against a runnable four-service manifest.
- `examples/04-export`: runnable manifest demonstrating the `export:` section and all three targets.
- Full doc-set harmonisation: README and getting-started dropped pre-alpha framing and now install from crates.io; Commands table and Documentation index added to README; manifest spec moved `dashboard:` and `export:` out of future-reserved; release process lists all seven crates; semver policy names the `lightshuttle` CLI.

### Notes for upgraders

- Two new crates are published: `lightshuttle-spec` and `lightshuttle-export`.
- The `export:` manifest key is no longer future-reserved; it is parsed and validated.
- Relative host volume paths in `volumes` are now resolved at manifest load time. Manifests that relied on the raw relative form being forwarded as-is should switch to absolute paths or keep using relative paths (they will be resolved correctly from the manifest's directory).

## [0.2.0] - 2026-05-30

Dashboard and observability release. Adds a local HTTP control plane with a web dashboard, live log and event streaming, a restart workflow, a bundled OpenTelemetry collector, orchestrator self-tracing and Prometheus metrics. Ships two new published crates and a round of network-surface hardening.

### Added

- New crate `lightshuttle-control` (#43): the local HTTP control plane and dashboard, served on `127.0.0.1`.
  - `LifecycleHandle` trait and `ManagerHandle` adapter exposing the running stack without leaking runtime types (#44).
  - HTTP control server wired into `up` with a `GET /healthz` probe (#45).
  - REST API `GET /api/resources` and `GET /api/resources/{name}` (#46).
  - WebSocket log streaming on `GET /ws/logs/{name}` (#47).
  - `POST /api/resources/{name}/restart` plus a `GET /ws/events` lifecycle event stream (#49).
  - Server-side rendered dashboard built with Askama and HTMX, with an embedded stylesheet and HTMX bundle (#50).
- New crate `lightshuttle-otel` (#51): bundles the `otel/opentelemetry-collector` container, injects the standard `OTEL_*` environment variables into resources and exposes an `observability.otel` manifest section.
  - Orchestrator self-tracing over OTLP and a Prometheus `/metrics` endpoint on the dashboard server (#52).
- `restart_one` lifecycle primitive on `LifecycleManager`, with three ordered lifecycle events (#48).
- `lightshuttle restart <resource>` CLI command that follows lifecycle events to completion, with a `--detach` flag (#49).
- `lightshuttle alias` command (`install`/`check`/`uninstall`) that manages the optional `lsh` shell alias: detects bash, zsh, fish and PowerShell, refuses to shadow a conflicting `lsh` on the PATH, and edits the startup file idempotently (#40).
- Optional `dashboard.port` manifest field (#45).

### Changed

- Dependency upgrades: `bollard` 0.18 to 0.21, `schemars` 0.8 to 1, `jsonschema` 0.17 to 0.46; `axum` gains the `ws` feature (#64). The generated JSON Schema now targets draft 2020-12.
- The lifecycle event channel moved from `mpsc` to `broadcast` so multiple consumers (dashboard, CLI, metrics) can subscribe; `LifecycleEvent` gained `serde::Serialize`.
- `LifecycleError::UnknownResource` was renamed to `LifecycleError::ResourceNotFound`.

### Security

- Published ports now bind to `127.0.0.1` by default instead of `0.0.0.0`, so managed services are not exposed to the wider network; a broader bind requires an explicit `address:host:container` mapping (#65).
- Generated resource passwords now use a cryptographically secure random source (#66).
- The control plane sets baseline security headers (`X-Content-Type-Options`, `X-Frame-Options`) and a same-origin Content Security Policy (#73).
- The `restart` client validates that `.lightshuttle/control.url` points at a loopback address (parsed, not prefix matched) and disables HTTP redirects (#72).

### Fixed

- Starting a resource now removes any container left over from a previous run before recreating it, so a second `up` or a `restart` no longer fails with a name conflict (#82).
- Container log chunks now carry the Docker emission timestamp instead of the read time, and the timestamp prefix is stripped from the forwarded bytes (#68).
- `augment_manifest` no longer overwrites a user resource named `lightshuttle_otel` (#67).
- The tracing subscriber is installed with `try_init`, returning an error instead of panicking on a double install (#69).
- The metrics pump no longer leaks a pending entry when a resource fails before becoming healthy (#71).
- The bundled collector healthcheck no longer always reports healthy; a crash now surfaces through the container exit status (#70).
- Database identifier length is bounded to the PostgreSQL 63 byte limit (#75).
- Interpolation references inside `command` and `healthcheck.test` are now validated statically (#76).

### Documentation

- `docs/spec/control-api.md` (REST and WebSocket surface), `docs/spec/observability.md` (spans and metrics) and `docs/tutorial/dashboard.md` (dashboard walkthrough).

### Notes for upgraders

- Two new crates are published: `lightshuttle-control` and `lightshuttle-otel`.
- Managed services now bind to loopback by default. Use the explicit `address:host:container` port form to expose a service on another interface.
- `LifecycleError::UnknownResource` is now `LifecycleError::ResourceNotFound`. This is a breaking change for direct consumers of `lightshuttle-runtime`.

## [0.1.0] - 2026-05-25

First public release. Ships a local development orchestrator able to read a Cargo-style manifest, build and run a graph of Docker services with lifecycle management, signal handling and service discovery via environment variables.

### Added

- Workspace and lint baseline (#14):
  - Cargo workspace with three crates: `lightshuttle` (CLI binary), `lightshuttle-manifest` (manifest model, parser and validator), `lightshuttle-runtime` (Docker runtime and lifecycle).
  - Workspace-wide lint baseline with `clippy::all` and `clippy::pedantic` configured as warnings, escalated to deny in CI.
  - Shared `rust-toolchain.toml` pinning a stable toolchain for reproducible builds.
- Continuous integration workflow (#15):
  - GitHub Actions pipeline running `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings` and `cargo test --workspace --all-features` on every push and pull request.
  - Toolchain pinned via `dtolnay/rust-toolchain` to match `rust-toolchain.toml`.
- Manifest v0 specification (#13, #17):
  - Prose specification at `docs/spec/manifest-v0.md` describing the YAML manifest format, the supported service kinds, the lifecycle contract and the deterministic ordering rules.
  - JSON Schema for the manifest, usable by editors for completion and validation.
- Manifest types, parser and validator (#16):
  - Strongly typed model for plans, services, build sources and dependencies.
  - YAML parser with structured error reporting and source spans.
  - Validator enforcing unique service names, well-formed dependencies, absence of cycles and consistency between service kinds and their fields.
- Docker runtime backend (#18):
  - Runtime backend built on `bollard`, talking to the local Docker daemon.
  - Pulls images, creates containers, attaches them to a per-plan network and streams logs.
  - Idempotent teardown with best-effort cleanup of containers and networks.
- Dockerfile build support (#20):
  - Services declared with a local Dockerfile source are built before being started, with build context resolution and per-service tags.
- Lifecycle manager (#19):
  - `LifecycleManager` orchestrating start-up in dependency order, readiness propagation and graceful shutdown.
  - `run_until_signal(...)` entry point that blocks until Ctrl+C or `SIGTERM`, then tears the plan down in reverse order.
- Service discovery via environment variables (#22):
  - Each service automatically receives `LIGHTSHUTTLE_<DEPENDENCY>_HOST` and `LIGHTSHUTTLE_<DEPENDENCY>_PORT` variables for every declared dependency, so dependants can reach them through Docker's user-defined network DNS without hard-coded host names.
- Command-line interface (#21):
  - Binary `lsh` (crate `lightshuttle`) with top-level commands: `up` to start a plan from a manifest, `down` to stop it, `validate` to check a manifest without running it, `logs` to tail container logs and `version`.

### Documentation

- README with vision, six features and anti-scope.
- CONTRIBUTING with trunk-based development conventions.
- SECURITY policy and Code of Conduct (Contributor Covenant 2.1).
- `docs/spec/manifest-v0.md` describing the manifest format end to end.

### Notes for upgraders

This is the first published version, so no upgrade path applies.

[Unreleased]: https://github.com/nubster-opensources/lightshuttle/compare/v0.6.1...HEAD
[0.6.1]: https://github.com/nubster-opensources/lightshuttle/releases/tag/v0.6.1
[0.6.0]: https://github.com/nubster-opensources/lightshuttle/releases/tag/v0.6.0
[0.5.0]: https://github.com/nubster-opensources/lightshuttle/releases/tag/v0.5.0
[0.4.0]: https://github.com/nubster-opensources/lightshuttle/releases/tag/v0.4.0
[0.3.1]: https://github.com/nubster-opensources/lightshuttle/releases/tag/v0.3.1
[0.3.0]: https://github.com/nubster-opensources/lightshuttle/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/nubster-opensources/lightshuttle/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/nubster-opensources/lightshuttle/releases/tag/v0.1.0
