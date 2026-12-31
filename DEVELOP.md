# DEVELOP — easy-os-zone

## Architecture

```
  zone file (Nickel)            easy-zone (lib)              coreland
  ───────────────────           ─────────────────            ─────────────────────
  { zones = [ ... ] }  ──▶  ZoneConfig (preset + overrides)  ──▶ zoned (zone-ctl/admin)
                            ZonePlan.create_ops()                 OP_SPAWN / OP_SET_QUOTA
                            DisplayPlan (heads 1..=4)             OP_BIND_DOMAIN / OP_ZONE_VM_*
                                                                  OP_DESTROY_ZONE
```

- `zone/src/lib.rs` is pure data (`#![forbid(unsafe_code)]`, `std`-less,
  serde only): `Preset`, `ZoneConfig`, `DisplayAlloc`, `VmConfig`,
  `ZoneService`, `ZonePlan`, `DisplayPlan`, `name_hash` (FNV-1a 32, matches
  `easy_svc::name::name_hash` / `initctl`).
- `zone-plan/src/main.rs` evaluates a Nickel file with
  `nickel-lang-core 0.19` (the same evaluator `easy-manifests` uses). Nickel
  numbers deserialize as `f64`; the `ZoneNcl*` structs convert to the typed
  `easy-zone` fields.
- Op codes mirror `easy_svc::zone` (coreland):
  `OP_SET_QUOTA=1015`, `OP_SPAWN=1010`, `OP_BIND_DOMAIN=1022`,
  `OP_DESTROY_ZONE=1023`, `OP_ZONE_VM_CREATE=1024`, `OP_ZONE_VM_RUN=1025`,
  `OP_ZONE_VM_DESTROY=1026`.

- `policy/src/lib.rs` (`zone-policy`): `Workload`/`Replica`/`Spawner`,
  `ZoneTable::place` (caps mask + memory limit + rotation), `reconcile`
  (reap dead, scale down, restart up to `max_restarts`, unhealthy slots keep a
  desired slot, `quota_max` rejection), `apply` (template change kills live
  replicas, resets the restart budget and bumps `generation`), `stop`,
  `pack_status`.

## Invariants (checked by `cargo test`)

- A `bare` preset must not share coreland services (it may start its own).
- A `service` preset must start an ABI server; an unknown ABI falls back to
  `unixulator`.
- A `vm` preset must have `guest_pages` in `1..=60` (vmmd `OP_VM_CREATE`).
- Display: shared head `0..=3`; dedicated heads `1..=4`; duplicate explicit
  heads are rejected by `zone-plan`.
- DMA rids must be non-zero.
- `ZonePlan::new` rejects zone ids >= 8 (`zoned` `MAX_ZONES`).

## Conventions

- Rust edition 2021; `#![forbid(unsafe_code)]` in `easy-zone`.
- Host tests run on `x86_64-unknown-linux-gnu`:
  `cargo test -p easy-zone -p zone-plan -p zone-policy --target x86_64-unknown-linux-gnu`.
- Nickel examples are checked by CI: `zone-plan --check nickel/examples/*.ncl`.
- No kernel/coreland dependency at build time: the crate is policy only; the
  `zoned` op codes are duplicated constants (keep them in sync with
  `easy-os-coreland/easy-svc/src/zone.rs`).

## Gotchas

- Nickel `deserialize` yields `f64` for integer literals; do not use `u8/u16`
  directly in the `ZoneNcl*` structs.
- `zone-plan --zone-env` emits the line format `zoned` parses (not JSON);
  `easy-manifests --zone-env` injects it into `zoned`'s env and replaces any
  existing `ZONE_PLAN=` entry.
- `display = { kind = "head", head = 255 }` is the "next free head" sentinel
  in `zone-plan` (allocated from `DisplayPlan`); explicit heads reserve their
  slot and duplicates fail.
- The four presets are **not** a closed type: `ZoneConfig::backend()` derives
  the backend kind from the fields (`vm` > `service` > `core` > `bare`) so a
  partially shared zone still reports `core`.
