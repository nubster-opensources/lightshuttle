# Export specification

`lightshuttle export <target>` turns a `lightshuttle.yml` manifest into
deployment artifacts. The same typed manifest that boots the stack
locally becomes the single source of truth for a `docker-compose.yml`
file, plain Kubernetes manifests or a Helm chart.

The pipeline has a compiler shape: the manifest is lowered into a neutral
model by resolving every resource exactly as `lightshuttle up` does, then
a per-target emitter renders that model. Because the lowering reuses the
runtime resolution, the image, port, environment and healthcheck a target
receives never drift from what `up` runs.

## CLI

```sh
lightshuttle export <target> [--output <dir>] [--force]
```

- `<target>` is one of `compose`, `kubernetes` or `helm`.
- `--output <dir>` chooses the output directory. The default is
  `./export/<target>`.
- `--force` is required to write into a non-empty directory.

Relative host volume paths in the manifest are resolved against the
manifest directory before export, so a generated artifact never carries a
path that only made sense relative to the manifest file.

## The `export:` section

The optional top-level `export:` section carries per-target overrides.
Every field is optional; an absent section resolves to the defaults
below. A resource named in any `resources` map must be a declared
resource, otherwise the manifest is rejected.

```yaml
export:
  compose:
    resources:
      <resource>:
        enabled: false        # omit this resource from the compose output
  kubernetes:
    namespace: <string>       # default: the project name
    replicas: <uint>          # default: 1
    image_pull_policy: Always | IfNotPresent | Never   # default: IfNotPresent
    resources:
      <resource>:
        enabled: false
        replicas: <uint>
        image_pull_policy: Always | IfNotPresent | Never
  helm:
    chart_name: <string>      # default: the project name
    chart_version: <string>   # default: the project version, else 0.1.0
    replicas: <uint>          # default: 1
    resources:
      <resource>:
        enabled: false
        replicas: <uint>
```

A per-resource value wins over the per-target value, which falls back to
the documented default. A resource declared `start: manual` is the
exception: it is exported down. Without a per-resource `replicas`, a manual
resource has `0` replicas on Kubernetes and Helm whatever the per-target
`replicas` says, and only an explicit per-resource count wakes it. Exclusion is expressed once, with
`resources.<name>.enabled: false`; there is no separate exclude list.

## Target matrix

| Target       | Output                                                        | Validated by            |
| ------------ | ------------------------------------------------------------- | ----------------------- |
| `compose`    | a single `docker-compose.yml`                                 | `docker compose config` |
| `kubernetes` | `namespace.yaml` plus one multi-document `<resource>.yaml`    | `kubeconform -strict`   |
| `helm`       | `Chart.yaml`, `values.yaml` and `templates/<resource>.yaml`   | `helm lint`             |

## Cross-cutting rules

These hold for every target.

- **Resource names.** Names are normalised to DNS-1123 labels for Kubernetes
  and Helm. The normalisation is injective: a name that already is a valid
  label passes through untouched, and any other name receives a deterministic
  suffix derived from it. Mapping `_` onto `-` alone was not injective, so
  `foo_bar` and `foo-bar` produced one identifier and one silently overwrote
  the other. Emission additionally refuses two artifacts at the same path.
- **Namespace.** A namespace derived from the project name is normalised like
  any other name. An explicit `export.kubernetes.namespace` is validated
  instead: it must already be a DNS label, and export fails when it is not.
  An explicit value is an intention, so it is never rewritten into something
  the user did not ask for.
- **Secret split.** Values declared under a resource's `secrets:` map are
  always treated as sensitive. For compatibility, environment keys are also
  treated as sensitive when their name contains `PASSWORD`, `PASSWD`, `PASS`,
  `SECRET`, `TOKEN`, `KEY`, `CREDENTIAL`, `AUTH`, `CERT` or `PWD`,
  case-insensitively. Kubernetes and Helm route them to a `Secret` using a
  placeholder value; Compose emits a `${<RESOURCE>_<KEY>}` reference, the
  resource name and the key joined by an underscore, uppercased, any other
  character replaced by `_` (key `POSTGRES_PASSWORD` of resource `db` gives
  `${DB_POSTGRES_PASSWORD}`). Two sources producing the same variable name
  are refused at export, naming each of them. Exported artifacts therefore
  require those values to be provisioned separately.
- **Native processes.** A manifest holding a `process` resource is refused,
  naming every such resource at once, sorted. A native process has no
  equivalent in Compose, Kubernetes or Helm, and exporting the rest would
  produce an artifact that misrepresents the project.
- **Built images.** A `dockerfile` resource has no registry image, so the
  generated build tag is emitted as the image reference. You are
  responsible for building and pushing that tag before applying a
  Kubernetes or Helm artifact.
- **Reproducibility.** A `postgres` or `redis` resource with no explicit
  `password` resolves to a freshly generated one on every run. Exporters do
  not embed that password; provision the corresponding environment or Secret
  value before deploying the generated artifact.

## Deployment placeholders

Every interpolatable field of a resource carries `${...}` references that
`lightshuttle up` resolves against the running stack. An export has no
running stack, so the two reference schemes are treated differently.

A `${resources.<name>.<property>}` reference is **resolved at export time**.
Its value depends on nothing but the hostname the target reaches a service
through, and that is known: the raw service name for Compose, the
DNS-sanitised name for Kubernetes and Helm. The reference never reaches the
artifact.

A `${env.<NAME>}` reference is **left for deployment time**, rendered in the
syntax of each target. Its value is not known at export time, and freezing
the export machine's environment into a deployment artifact would be a
silent lie.

| Source | Compose | Kubernetes | Helm |
| --- | --- | --- | --- |
| `${env.N}` | `${N}` | export refused, naming every such variable | `{{ required "variables.N is required" .Values.variables.N }}` |
| `${env.N:-d}` | `${N:-d}` | `d`, frozen in place | `{{ .Values.variables.N \| default "d" }}` |
| `${resources.X.host}` | `X` | `dns_name(X)` | `dns_name(X)` |
| `${resources.X.port}`, and any other non-sensitive property | the value | the value | the value |
| `${resources.X.password}` or `.url`, in an `env:` value | secret key: `${<RESOURCE>_<KEY>}` | secret key: `'***'` in the `Secret` | secret key: `'***'` in `stringData` |
| the same, anywhere else | export refused | export refused | export refused |
| a literal `$` | `$$` | unchanged | unchanged |
| the escape `${{ x }}` | `$${ x }` | `${ x }` | `${ x }` |
| a literal `{{` | unchanged | unchanged | `{{ "{{" }}` |

Further rules:

- A variable name must match `[A-Za-z_][A-Za-z0-9_]*` for every target.
  Compose interpolation and Helm value keys both require it, so a name that
  does not match is refused rather than emitted in a form one target would
  misread.
- Kubernetes substitutes nothing at deploy time, so it refuses an export
  whose variables have no default, and the refusal names **all** of them at
  once: reporting only the first would turn fixing a manifest into one
  re-export per missing variable.
- Helm declares every referenced variable under a top-level `variables:` key
  in `values.yaml`, with an empty value. Sprig's `default` treats an empty
  value as absent, which reproduces the `:-` semantics of the manifest
  exactly. Override one with `--set variables.N=value`.
- A reference to a credential-bearing property (`password`, `url`) makes the
  environment key receiving it a secret, whatever the key is called. A key
  such as `DATABASE_URL` carries no marker any name heuristic would catch,
  so only this propagation keeps it out of the artifact.

## Compose mapping

One service per enabled resource, keyed by the resource name.

- Pulled images map to `image:`; `dockerfile` resources map to a `build:`
  block plus the tagged `image:`.
- Published ports default to a `127.0.0.1` host bind, preserving the
  not-exposed-by-default posture of `lightshuttle up`. A manifest port
  with an explicit `address:host:container` form keeps that address.
- A resource declared `start: manual` carries `profiles: ["manual"]`, so
  `docker compose up` leaves it down until it is asked for by name or with
  `--profile manual`.
- `depends_on` uses the long form with `condition: service_healthy`.
- Named volumes are declared in the top-level `volumes:` block.
- Sensitive environment keys use `${<RESOURCE>_<KEY>}` references and must be
  supplied to Compose by the caller, through the environment or a `.env` file
  next to the generated file.
- `working_dir` is emitted. An unresolved `${env.NAME}` becomes the `${NAME}`
  form Compose understands, and a literal `$` is escaped to `$$` so Compose's
  own interpolation pass leaves it alone.
- Healthchecks carry `test`, `interval`, `timeout`, `retries` and
  `start_period`.

## Kubernetes mapping

Per enabled resource: a `Deployment`, a `ClusterIP` `Service`, a
`ConfigMap` and a `Secret` for the environment split, and a
`PersistentVolumeClaim` per named volume. A `Namespace` is emitted once.

- `replicas` and `imagePullPolicy` come from the resolved `export:`
  values. A manual resource gets `replicas: 0` unless its own `replicas`
  says otherwise.
- Environment is referenced with `envFrom` against the `ConfigMap` and
  `Secret`.
- The manifest healthcheck maps to a `readinessProbe` and a
  `livenessProbe`: `interval` to `periodSeconds`, `timeout` to
  `timeoutSeconds`, `retries` to `failureThreshold` and `start_period` to
  `initialDelaySeconds`.
- The Kubernetes API requires each of those to be at least 1, while the
  manifest accepts sub-second durations and `retries: 0`. Durations therefore
  round up, with a floor of one second, and a `retries` of zero emits a
  `failureThreshold` of one. Rounding up rather than down keeps the emitted
  probe at least as patient as the manifest asked for.
- Named volumes become a `PersistentVolumeClaim` (`ReadWriteOnce`, `1Gi`);
  anonymous volumes become an `emptyDir`; host paths become a `hostPath`. The
  default data volume of a `postgres` or `redis` resource is a named volume
  (`lightshuttle_<project>_<resource>_data`), so it exports as a claim, not as
  an `emptyDir`.

## Helm mapping

A chart whose `templates/` reach parity with the Kubernetes target while
the knobs surface in `values.yaml`.

- `values.yaml` carries, per service, `replicas`, `image`
  (`repository`, `tag`, `pullPolicy`, and `digest` when the reference is
  digest pinned) and the `env` and `secrets` maps. It also carries a
  top-level `variables:` map, one empty entry per `${env.NAME}` reference
  found anywhere in the stack.
- An image reference holding a variable is published whole, under
  `image.reference`, instead of being split into `repository` and `tag`. No
  analyser can tell a missing tag from a tag that is still a placeholder, and
  the wrong guess would deploy `latest` without saying so. Such a service has
  no separate `repository` and `tag` knob; that is the accepted price.
- `repository` is the registry qualified repository, so a registry serving
  on a custom port keeps its `host:port` prefix intact.
- Templates reference `{{ $svc.replicas }}` and render the image as
  `{{ $svc.image.repository }}@{{ $svc.image.digest }}` when a digest is
  present, `{{ $svc.image.repository }}:{{ $svc.image.tag }}` otherwise. The
  environment is rendered with `{{- range $k, $v := $svc.env }}`.
- A value of `values.yaml` that holds a placeholder is rendered through
  `tpl`, since `values.yaml` is data and Helm does not template it
  otherwise. `tpl` is used only for a service that actually has one, so a
  chart that gains nothing from it does not pay its injection surface
  either. Any literal `{{` reaching a templated value is escaped to
  `{{ "{{" }}`, which Go renders back to a literal `{{`.
- Services are accessed with `index .Values.services "<name>"` so
  DNS-sanitised names containing a dash resolve.
- Volumes are represented exactly as the Kubernetes target represents them: a
  claim for a named volume, a `hostPath` for a host path, an `emptyDir` for an
  anonymous volume. The pod volume names are the same in both targets, so the
  two artifacts can be compared rather than merely assumed to agree.

## Validation

Each target carries an offline validation in the test suite, exercised in
CI:

```sh
cargo test -p lightshuttle-export -- --ignored
```

The checks run `docker compose config`, `kubeconform -strict` and
`helm lint` against generated output, skipping any tool that is not
installed.

See the [export tutorial](../book/src/tutorials/export.md) for a step-by-step
walkthrough.
