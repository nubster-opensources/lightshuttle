# Reach one resource from another

Every LightShuttle project runs on its own network where containers find
each other by name. This guide shows how that network works, how to address
a resource, and the two ways a container can discover its dependencies.

For the reasoning behind the per-project network and the two wiring styles, see
[Networking and service discovery](../explanation/networking.md). For the
underlying rules, see the [Networking section of the manifest
specification](https://github.com/nubster-opensources/lightshuttle/blob/main/docs/spec/manifest-v0.md).

## Address a resource by its name

At `up` time LightShuttle creates a dedicated Docker bridge network named
`lightshuttle-<project>` and removes it at `down`. Every container joins it
with a DNS alias equal to its resource name, so containers reach each other
by that name. The `host` property of a resource resolves to exactly this
alias:

```yaml
project:
  name: discovery-demo

resources:
  db:
    postgres:
      version: "16"

  cache:
    redis:
      version: "7"

  app:
    container:
      image: alpine:3.20
      command: ["sh", "-c", "echo db=$DB_HOST cache=$CACHE_URL && sleep 3600"]
      env:
        DB_HOST: ${resources.db.host}
        CACHE_URL: ${resources.cache.url}
```

`DB_HOST` becomes `db`, the resource name, which is the hostname `app`
uses to open a connection on the project network.

## Rely on project isolation

Two projects never collide: each sits on its own
`lightshuttle-<project>` network, so a resource named `db` in one project
is unreachable from another. You can run several stacks side by side
without port or name clashes. A project name that already is a DNS label
(lowercase letters, digits and hyphens) is used as written. Any other name
is normalised and receives a deterministic suffix derived from the original,
so two different names never end up on the same network: `foo_bar` and
`foo-bar` stay apart. A network named `lightshuttle-<project>` that was
created by hand, without the `lightshuttle.project` label LightShuttle puts
on its own, is refused rather than reused.

## Reach a native process, and be reached by it

A `process` resource runs on your machine, not on the project network, so
it has no DNS alias. The `host` it advertises depends on who asks:

| Consumer | Target | `${resources.<name>.host}` |
|---|---|---|
| Container | Container | the resource name, resolved by the project network |
| Container | Process | `host.docker.internal` |
| Process | Container | `127.0.0.1`, with the port the container publishes on the host |
| Process | Process | the address in `LIGHTSHUTTLE_BIND_ADDRESS` |

To make `host.docker.internal` resolve on every engine, LightShuttle adds
an extra host for `host.docker.internal` to every container: `host-gateway`
on Docker Desktop, and the project network gateway on a Linux engine, the
address the process listens on (`LIGHTSHUTTLE_BIND_ADDRESS`).

`LIGHTSHUTTLE_BIND_ADDRESS` is exported into the environment of each
process. A server started as a process should listen on it: it is the
loopback address on Docker Desktop, or when the project holds no container,
and the project network gateway on a Linux engine, where a server bound to
loopback would be unreachable from containers. It is never `0.0.0.0`, so a
development service is not exposed to your local network.

Three rules follow, enforced by `lightshuttle validate`:

- a process declares an optional `port`; referencing the `host` or `port`
  of a process that declares none is an error;
- a process has no `url`: build the address from `host` and `port`;
- a process can only depend on a container that publishes a port, because
  that published port is how it reaches the container.

## Discover a dependency with zero configuration

For every dependency, LightShuttle also injects each property of that
dependency as an environment variable named `LSH_<DEP>_<PROPERTY>`,
upper-cased. With `db` as a dependency, the container receives:

| Variable | Resolves to |
|---|---|
| `LSH_DB_HOST` | `${resources.db.host}` |
| `LSH_DB_PORT` | `${resources.db.port}` |
| `LSH_DB_DATABASE` | `${resources.db.database}` |
| `LSH_DB_USER` | `${resources.db.user}` |
| `LSH_DB_PASSWORD` | `${resources.db.password}` |
| `LSH_DB_URL` | `${resources.db.url}` |

The same pattern applies to every dependency: `LSH_CACHE_HOST`,
`LSH_CACHE_URL`, and so on.

## Choose explicit or automatic wiring

The two styles coexist on purpose:

- **Explicit interpolation** (`DATABASE_URL: ${resources.db.url}`) keeps
  your application portable. It reads the standard `DATABASE_URL` that
  every language ecosystem already understands, with no LightShuttle
  knowledge baked in.
- **Automatic `LSH_<DEP>_<PROP>`** variables are a zero-configuration
  escape hatch for wiring a quick script without editing the manifest.

Prefer explicit interpolation for application code you might run outside
LightShuttle; reach for the `LSH_*` variables for throwaway glue.
