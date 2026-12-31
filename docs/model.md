# Zone model (easy-os-zone)

## What a zone is

`coreland/docs/zone.md`: a zone is a ring-3 isolation boundary, not a kernel
object:

1. **capability isolation** — caps are minted/granted only inside a zone;
2. **an independent address space** — per-task page tables;
3. **an independent supervisor subtree** — a zone's services are children of
   its manager; killing the manager reclaims the subtree.

## Presets vs configuration

The four presets (`bare` / `core` / `service` / `vm`) are defaults; a zone is a
`ZoneConfig` record whose fields are all overridable:

| field | meaning |
|---|---|
| `name` | zone name (`[A-Za-z0-9._-]`, <= 64 bytes) |
| `preset` | `bare` / `core` / `service` / `vm` (defaults only) |
| `shared` | coreland services shared with the zone (`vfsd`, `imagefsd`, `minixfsd`, `stored`, `netd`, `displayd`, `timerd`, `memd`, `named`, `platformd`, `consoled`) |
| `services` | services started inside the zone (ABI server + own services) |
| `display` | `none` / `head N` (shared displayd) / `dedicated N` (own displayd) |
| `vm` | `{ guest_pages = 1..60, entry_rip }` (vm preset) |
| `quota` | `zoned` dynamic-instance quota (0 = unlimited) |
| `caps` / `mem_limit` | placement filter / memory limit (pages) |
| `dma_rids` | PCI requester ids whose DMA domain is bound to the zone |

Partial sharing is simply a shorter `shared` list (e.g. only `netd` +
`displayd`); a `bare` zone may still start its own `displayd` or `vfsd`.

## zoned op mapping

`ZonePlan::create_ops()` (in order):

1. `OP_SET_QUOTA(1015)` `[zone, quota]` when `quota != 0`;
2. `OP_SPAWN(1010)` `[zone, name_hash(service)]` per service;
3. `OP_BIND_DOMAIN(1022)` `[zone, rid]` per `dma_rids`;
4. `OP_ZONE_VM_CREATE(1024)` `[zone, guest_pages]` for the vm backend.

`destroy_ops()` → `OP_DESTROY_ZONE(1023)` `[zone]` (zoned kills the zone's
pids, tears down its DMA domains and destroys its VM).
`vm_run_ops()` → `OP_ZONE_VM_RUN(1025)` `[zone, entry_rip]`.

All admin ops (`SET_QUOTA`, `BIND_DOMAIN`, `ZONE_VM_CREATE`, `ZONE_VM_RUN`,
`ZONE_VM_DESTROY`, `DESTROY_ZONE`) are on the `zone-admin-ctl` endpoint
(badge 2); plain `zone-ctl` (badge 1) gets `EACCES`.

## Display

`displayd` (coreland) has `MAX_HEADS = 4` scanout heads
(`OP_HEAD_COUNT(12)`, `OP_ACQUIRE_HEAD(13)`, `OP_GET_FRAME_HEAD(18)`), each
with its own `MAX_BUFFERS` buffers. A shared displayd can give each zone a
head; a zone can also own a dedicated `displayd` instance (`heads = 1..4`).
The per-zone compositor (windows/X11/Wayland clients) is out of scope here.
