# easy-os-zone

**Zone policy / configuration layer for easyos.**

An easyos *zone* is a ring-3 isolation boundary (capability isolation + its
own address space + a supervised subtree). The kernel only provides
mechanisms (`TCB`/`VSpace`/`Frame`/`Endpoint`/`Notification`), and coreland
provides the zone bookkeeping service (`zoned`: quota, pid ownership,
generation, spawn/kill delegation, DMA-domain binding, zone VM binding).

What a zone *contains* is policy — and this repository is that policy layer.
It replaces the retired cube repository (zone policy only; no OCI
registry/TLS/Dockerfile builder/desktop compositor here).

## Presets (defaults, not hard types)

| preset | shares | runs inside the zone | example |
|---|---|---|---|
| `bare` | nothing from coreland (kernel mechanisms only) | the zone's own services | `preset = "bare"` |
| `core` | default coreland services (`vfsd`/`netd`/`displayd`/`timerd`/`memd`/`named`/`platformd`) | the zone's own services | `preset = "core"` |
| `service` | core | core + an ABI translation server (`unixulator` linux / `darwulator` darwin / `windulator` windows / `andrulator` android) — a container | `preset = "service"` |
| `vm` | core | core + `vmmd` guest (seL4 VCPU ABI) | `preset = "vm"` |

A preset only fills defaults. Every field can be overridden, so **partial
sharing** is just a list: `shared = ["netd", "displayd"]` shares only those two
coreland services; a bare zone can still start its own `displayd`.

## Display

`displayd` supports multi-head scanout (`MAX_HEADS = 4`). A zone can get:

- `display = { kind = "head", head = N }` — a scanout head (`0..=3`) of the
  shared `displayd`;
- `display = { kind = "dedicated", heads = N }` — a dedicated `displayd`
  instance owned by the zone (`1..=4` heads);
- no display (`kind = "none"`, default).

`DisplayPlan` allocates heads across zones and rejects duplicates.

## Layout

| path | role |
|---|---|
| `zone/` (`easy-zone` lib) | `Preset`, `ZoneConfig`, `DisplayAlloc`, `VmConfig`, `ZoneService`, `ZonePlan` (ordered `zoned` ops), `DisplayPlan`, validation, JSON round-trip |
| `policy/` (`zone-policy` lib) | placement (caps/mem filter, rotating), per-workload and cluster quota, restart cap/health, reconcile (reap/scale up/down), rollout (generation bump on template change); host-testable via the `Spawner` trait |
| `zone-plan/` (`zone-plan` bin) | evaluates a Nickel zone file (`nickel-lang-core`) into validated `ZoneConfig`s; prints JSON (`plan`) or the `zoned` op sequence (`--ops`) or validates only (`--check`) |
| `nickel/examples/system.ncl` | four presets + partial sharing example |
| `nickel/examples/partial.ncl` | partial sharing + dedicated display example |
| `docs/` | model, `zoned` protocol mapping, relation to coreland |
| `.github/workflows/ci.yml` | host tests (easy-zone/zone-plan/zone-policy) + Nickel example checks (manual `workflow_dispatch`, same convention as the other easyos repos) |

## Quick start

```sh
cargo test --target x86_64-unknown-linux-gnu
cargo run -p zone-plan -- --check nickel/examples/system.ncl
cargo run -p zone-plan -- --ops nickel/examples/system.ncl
cargo run -p zone-plan -- nickel/examples/system.ncl
```

`--zone-env` prints `ZONE_PLAN=<line format>` (a startup env entry for
`zoned`; pass it to `easy-manifests --zone-env "<line>"` or
`--zone-env @file` to inject it into the `zoned` service env, replacing any
`ZONE_PLAN=` from the ncl). The line format is
`idx=<n>;zone=<name>;preset=<p>;quota=<n>;services=<a,b>;dma=<rid,rid>;vm=<pages>`
(`|` separates zones).

`--ops` prints one line per `zoned` operation (`<zone> <op> <words...>`,
`(run)` / `(destroy)` markers), using the coreland `easy_svc::zone` op codes:
`OP_SET_QUOTA(1015)`, `OP_SPAWN(1010)`, `OP_BIND_DOMAIN(1022)`,
`OP_ZONE_VM_CREATE(1024)`, `OP_ZONE_VM_RUN(1025)`, `OP_ZONE_VM_DESTROY(1026)`,
`OP_DESTROY_ZONE(1023)`.

## Boundary

- This repository is **policy/configuration only**. It does not spawn tasks
  (coreland `init` is the single spawner; `zoned` delegates to it), does not
  provide services, and does not touch the kernel.
- Kernel: `easy-os-kernel`. Mechanism services: `easy-os-coreland`
  (`zoned`, `vmmd`, `displayd`, ...). Linux ABI server: `unixulator` (external).
- This repo supersedes the retired cube repository for zone policy; its OCI
  registry/TLS/builder/desktop pieces are out of scope.
