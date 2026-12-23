# The resource lifecycle

A LightShuttle stack is not a flat list of containers to start. It is a graph,
and the runtime treats it as one. Understanding that single idea explains why
`up` boots in the order it does, why a dependent never starts too early, and why
`down` and Ctrl+C leave nothing behind.

## A stack is a dependency graph

Every dependency edge, whether you wrote it as an explicit `depends_on` or
created it implicitly with a `${resources.<name>.*}` interpolation, becomes an
edge in a graph. The two kinds are merged and de-duplicated, so the graph is the
single source of truth about ordering. From it the runtime builds a lifecycle
plan: a topological walk where a resource is only reached once everything it
depends on has been reached.

The payoff of modelling it as a graph rather than a sequence is parallelism with
correctness. Resources that share no edge have no reason to wait for each other,
so they start concurrently. Only real dependency edges force serialisation. A
stack with one database and three unrelated services boots the three services in
parallel, each gated only on the database.

## Startup is gated on readiness, not on "started"

Starting a container is not the same as the thing inside it being usable. A
Postgres process accepts the start command long before it accepts connections.
If a dependent started the moment its dependency's container existed, it would
race a half-ready service and fail intermittently. That class of flake is
exactly what the lifecycle is designed to remove.

So the runtime gates on readiness, not on existence. A resource is ready, and
only then unblocks its dependents, when:

- its healthcheck succeeds, if one is defined, in the manifest or by a
  `HEALTHCHECK` in the image; or
- its container reports a `running` state, if neither defines one.

A native `process` resource has no healthcheck: it is ready once it runs,
and it stays `running`, never reported as healthy. A process is a
long-running service, so any exit, whatever the status code, is a failure.

The managed kinds (`postgres`, `redis`) ship a built-in healthcheck, so a
dependent waits for a real connection rather than a started process. For a plain
`container`, "running" is the default, which is why adding your own healthcheck
matters when the process needs warm-up time. The how-to guide
[Wire dependencies and gate on readiness](../how-to/dependencies-and-health.md)
covers how to declare those edges and checks.

## Lifecycle events are the spine

As it walks the plan, the manager emits a stream of events for each resource:
it has *started*, it has become *healthy*, it has *failed* or it has been
*stopped*. Three more events describe the stack as a whole: it has started
(every resource has reached a ready state), it is stopping, and it has
stopped. At any moment a resource also carries one of five statuses:
`pending`, `starting`, `running`, `failed` or `stopped`. These events are
not just logging. They are the contract the rest of the system observes: the
control plane consumes them to drive the dashboard, and the metrics pump uses
the started-to-healthy transition to record how long each resource took to come
up. Modelling progress as an event stream, rather than as polled state, is what
lets several observers watch the same boot without coupling to the runtime's
internals.

## Shutdown is the reverse walk, with a grace window

Once the stack is up, the manager supervises it and waits for a signal. On
SIGINT (Ctrl+C) or SIGTERM it tears the stack down in the reverse of the startup
order: dependents stop before the resources they relied on, so nothing is pulled
out from under a still-running consumer.

Each resource is given a grace window to stop cleanly. The runtime sends SIGTERM
and waits; only if the resource overruns the window does it escalate to SIGKILL.
The window defaults to 10 seconds and is tunable with `--grace`, which is the
knob you reach for when a service needs longer to flush in-flight work. After
the containers are gone, the per-project network is removed too, so a stopped
stack leaves no orphaned Docker resources behind. The teardown is written to
stay idempotent: a partial shutdown can be re-run safely.

`lightshuttle down`, run from another terminal, asks the supervisor for this
same teardown through its control plane, and waits for it to end. If the control
plane does not answer, it sends SIGTERM (not on Windows). When the supervisor
takes longer than the grace of `down` allows for the whole stack, a second
request makes it skip the grace that remains, as a second Ctrl+C does. `down`
then sweeps whatever is left, which is all it does when the supervisor is
already dead.

## Running in the background

`lightshuttle up --detach` starts the same supervisor as a separate process and
returns once every resource is ready. If the stack does not start, it exits
non-zero and shows why. Ctrl+C before that point stops what was started.

The supervisor no longer depends on the terminal: closing it does not stop the
stack. `lightshuttle down` does. One supervisor runs per project, in the
background or not, so a second `up` is refused either way.

What the supervisor would have printed goes to
`.lightshuttle/<project>/supervisor.log`, which each `up --detach` starts afresh.
The output of a native process is not in it; it stays on the dashboard.

On Windows, some terminals and CI runners keep every program they start in a job
that ends with them. When such a job does not let the supervisor out, `up`
prints a warning, and the stack stops with the job.

## Native processes

A `process` resource is a program run directly on your machine, in its own
process group. The runtime supervises it for as long as the stack is up and,
on shutdown, stops the whole group within the same grace window as a
container. Its output is kept in the memory of the running `up`, so it is
read on the dashboard rather than with `lightshuttle logs`.

Containers are found again by asking the daemon what it holds. A process
has no such registry, so the runtime records each one in
`.lightshuttle/<project>/processes.json`. If `up` is killed and leaves a
server holding its port, `lightshuttle down` reads that file and reclaims
the processes, leaving alone any record whose process number no longer
names the process it was written for.

The per-project network is only created when the plan holds a container. A
project made only of `process` resources creates no network and needs no
Docker daemon at all; `down` then skips the container sweep and still
reclaims the processes.

## Resources started on demand

A resource declared `start: manual` is part of the graph but not of the boot:
`up` registers it as `stopped` and does not wait for it. Start it from the
dashboard or with `POST /api/resources/{name}/start`, and stop it the same way.

- A start walks up first: the stopped resources it depends on come up in
  order, each after the health of its own dependencies. Then it walks down: a
  `manual` resource brings up its stopped dependents, an `automatic` one only
  its `automatic` dependents. `?cascade=false` skips the walk down.
- A stop walks the other way: running dependents first, in reverse order, then
  the resource. A dependent never keeps running without its dependency.
- An `automatic` resource may not depend on a `manual` one, since `up` would
  have to start what it was told to leave alone.
- A `manual` resource that exits with status 0 is finished, not broken: it
  reads `stopped` with its `exit_code`. Any other end, and any end of an
  `automatic` resource, is a failure.
- Only one operation at a time holds a resource and the resources it needs.
  A second one is refused with `409` rather than queued.

## Why this shape

A development orchestrator earns trust by being boring in two moments: boot and
teardown. Boot must be reproducible, so a teammate running `up` on a fresh
checkout sees the same ordering you do, with dependents never observing a
half-ready dependency. Teardown must be complete, so iterating dozens of times a
day does not silently accumulate dead containers and networks. The graph model,
readiness gating and reverse-order shutdown with a grace window are the three
mechanisms that together make those two moments dependable.

## Where to go next

- To see how a ready resource is actually reached over the network, read
  [Networking and service discovery](networking.md).
- For the crate that owns this logic, read
  [The crate architecture](architecture.md).
- For the task-level steps, see
  [Wire dependencies and gate on readiness](../how-to/dependencies-and-health.md).
