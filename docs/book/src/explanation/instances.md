# Instances: the primary and its forks

A manifest describes a stack. An instance is one running copy of that stack.
`lightshuttle up` has always started one copy, called the primary instance. A
fork is a further instance of the same manifest, kept apart from the primary and
from every other fork, so that two copies of one stack, for example one per Git
worktree, can run side by side without touching each other.

This page explains how the runtime tells instances apart and what it keeps
separate. The decisions and the options that were rejected live in the
[design note](https://github.com/nubster-opensources/lightshuttle/blob/main/docs/design/instances.md).

## What a fork does not do yet

The isolation described below is in the runtime, and a fork is reachable from
the Rust API. There is no command that creates one yet: `lightshuttle up`,
`down`, `ps` and `logs` keep targeting the primary instance, and nothing in the
manifest selects a fork. A stack that never uses a fork behaves exactly as it
did in 0.6.1, including the names of its containers, network, volumes and
labels, and the layout of `.lightshuttle/`.

## The effective name

Every name the runtime derives from the project name goes through one value, the
effective name. It is the project name for the primary instance and
`<project>.<key>` for a fork. A project name never holds a dot, so the join is
reversible and no project can collide with a fork of another one. The key is a
lowercase DNS label of at most 32 characters.

For a project `shop` and a fork with the key `feat-x-a1b2c3`:

| Object | Primary instance | Fork |
| --- | --- | --- |
| Container | `shop_api` | `shop.feat-x-a1b2c3_api` |
| Network | `lightshuttle-shop` | derived from `shop.feat-x-a1b2c3` |
| Managed data volume | `lightshuttle.shop.db.data` | `lightshuttle.shop.feat-x-a1b2c3.db.data` |
| Named volume `cache` | `cache` | `lightshuttle-vol.shop.feat-x-a1b2c3.cache` |
| Locally built image | `lightshuttle/shop_api:dev` | `lightshuttle/shop.feat-x-a1b2c3_api:dev` |
| State directory | `.lightshuttle/shop/` | `.lightshuttle/shop.feat-x-a1b2c3/` |

## Ownership is decided by a label

Every container, network and managed volume carries the label
`lightshuttle.project`. For the primary instance its value is the project name,
as before. For a fork it is the effective name, and the fork also carries
`lightshuttle.stack` (the project), `lightshuttle.instance` (the key) and
`lightshuttle.worktree` (the absolute path of the manifest directory).

An object belongs to an instance if, and only if, its `lightshuttle.project`
label equals that instance's effective name. Docker applies the filter on the
server, so a listing made for the primary instance cannot return a fork, and
`down` of the primary instance cannot stop or remove a fork, whichever code path
it takes. What the primary instance created with 0.6.1, which carries only
`lightshuttle.project=<project>`, is still recognised and cleaned up by it.

As a second line of defence, the runtime reads the labels of an existing
container before it removes one by name. A container that carries the requested
name but belongs to another instance is left untouched and the start fails with
`RuntimeError::NotOwned`, naming the owner.

Two forks that are given the same key from two directories would have the same
effective name, and each directory would keep its own state for it. The second
one is refused with `RuntimeError::InstanceKeyTaken`, which names the directory
of the first, as long as the first has a network, a container or a managed data
volume on the daemon. A fork made only of native processes has none of those,
so its key is not protected this way.

## What is isolated in a fork

- **Names and labels.** Containers, images, networks and volumes use the
  effective name, as in the table above.
- **Network.** A fork has its own project network. The network alias of a
  resource is its resource name in every instance, so `db` resolves inside each
  network to that instance's own database.
- **Volumes.** The managed data volume of a resource, and a volume you name
  yourself, take the fork's name. A volume you name is never shared with the
  primary instance.
- **State directory.** The process registry, the supervisor lock and the
  generated passwords live under `.lightshuttle/<effective name>/`.
- **Host ports.** In a fork, every fixed host port is replaced by port 0. For a
  container, Docker chooses a free port and the runtime reads it back once the
  container runs. For a `process`, the runtime reserves a free loopback port and
  gives it to the program in the `PORT` environment variable. A `process` that
  declares a port and also sets `PORT` in its `env` is refused in a fork, with
  an error naming the resource, because that `PORT` would replace the reserved
  one; the primary instance keeps it as declared. A fork never uses a host port
  that the manifest declares for any resource, since the primary instance may be
  using it: a reserved port that is one of them is drawn again, and a container
  that the daemon binds to one is stopped and the start fails. References such as
  `${resources.api.port}` and `${resources.api.url}` render the real port, so a
  dependant sees the address that is actually listening. The primary instance
  keeps its fixed ports and reads nothing back.
- **Telemetry collector.** With OpenTelemetry enabled, each instance starts its
  own collector, reachable by its containers under the alias `lightshuttle_otel`.
  A process of a fork is given the host and port of the collector of its own
  instance, never those of another one.
- **Ports across restarts.** The port a process or a container of a fork was
  published on is kept when it restarts, because its dependants already hold it.
  If that port was taken by another program in the meantime, the restart fails
  and the dependants that read it are failed too, rather than being left
  pointing at a port nobody serves. Between the stop and the restart the port
  is free, and the dependants keep running during that time: this comes with
  keeping the port, and a restart is short, but another program can take the
  port in that window, which is what the check above catches.
- **A resource that ends on its own.** When a process or a container of a fork
  that published a port ends by itself, or fails to become ready, its port is
  free again. Its running dependants are stopped and failed, naming the
  dependency, instead of staying wired to a port that another instance may be
  given. A process that does not listen on its reserved port is stopped too, so
  it cannot keep holding a port of another instance.

## Limits that fail closed

A fork refuses to start something it cannot make reachable, and says why,
instead of publishing an address that does not work.

- **A container with a UDP port or a non-loopback `host_ip`.** The host port of
  a fork is chosen by the daemon and read back on the loopback address. A
  container that declares a UDP port, or a `host_ip` other than the loopback
  address, has no such port to read, and the start fails with
  `RuntimeError::MissingPublishedPort`.
- **A process must read its port from `PORT`.** The runtime has reserved that
  port for it and nothing else is routed to the program. A program that listens
  on a port of its own is not found where the dependants look. If it exits
  because that port is held by another instance, the error carries the hint
  `PORT=<n>`; if it keeps running without listening, the start fails with the
  same hint.
- **A process with a port is waited for.** Before its dependants start, the
  runtime probes the reserved port, on the loopback address or on the address
  the process binds to, for up to 60 seconds. It fails the start if nothing
  listens by then or if the process ends first.

## A known asymmetry in telemetry

In the primary instance the injected collector publishes no port on the host. A
`process` resource of the primary instance is given the address
`127.0.0.1:<otlp_grpc_port>`, but nothing listens there, so its traces are not
delivered. In a fork the collector declares its gRPC
port, the daemon binds a free one, and the process reaches its own collector.
This is tracked in
[#444](https://github.com/nubster-opensources/lightshuttle/issues/444).

## For users of the crates

The Rust API changed to carry the instance everywhere a project name used to
go. The [changelog](https://github.com/nubster-opensources/lightshuttle/blob/main/CHANGELOG.md)
lists the migration; the pieces to know are:

- `InstanceScope` names an instance. `InstanceScope::primary(project)` is the
  instance `up` starts; `InstanceScope::keyed` builds a fork.
- `ContainerSpec` and `ProcessSpec` expose `scope()` where they used to expose a
  `project` field, and `PlanNode` carries a `scope`.
- `InstanceInventory` replaces `ProjectInventory`, and `sweep_instance` replaces
  `sweep_project`.
- `lower_spec` lowers a resource to the spec the runtime starts, without the
  outputs a dependant reads, which in a fork exist only once the port is
  reserved.
- `augment_manifest_for_scope` adds the telemetry collector for a given
  instance; `augment_manifest` is the same in the primary instance.
- `ResourceRuntime::published_ports` returns the `PublishedPort`s a resource was bound
  on. `ProcessSpec::pinned_port` asks the runtime to reuse a port on restart.

## Where to go next

- For how a resource reaches another one over the network, read
  [Networking and service discovery](networking.md).
- For startup, readiness and shutdown, read
  [The resource lifecycle](lifecycle.md).
