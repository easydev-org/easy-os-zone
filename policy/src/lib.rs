//! zone-policy — placement, quota, health and rollout policy for easyos zones.
//!
//! The pure strategy layer over [`easy_zone::ZoneConfig`] (the mechanism layer
//! is coreland's `zoned`: quota, pid ownership, spawn/kill delegation, DMA
//! domain and zone VM binding). This crate decides *where* a workload's
//! replicas go and *how* they are reconciled:
//!
//!   * [`ZoneTable`] — the set of zones (from `easy-os-zone` plans), each with
//!     its capability mask (`caps`) and memory limit (`mem_limit`);
//!   * [`place_zone`] — choose a zone for a replica: requires
//!     `(zone.caps & workload.req_caps) == workload.req_caps`, and a memory
//!     limit that fits `replicas * quota_mem`; rotates across zones by
//!     replica index (like cube_rs's placement);
//!   * [`Workload`] / [`reconcile`] — desired replicas, restart cap
//!     (`max_restarts`), cluster-wide quota (`quota_max`), generation bump on
//!     a template (argv/env) change, reap of dead replicas;
//!   * [`Spawner`] — the side effect interface (`spawn`/`alive`/`kill`), so
//!     the policy is host-testable and a ring-3 driver can implement it over
//!     `zoned` `OP_SPAWN`/`OP_KILL`/`OP_ZONE_VM_RUN`.
//!
//! Everything here is `#![forbid(unsafe_code)]` and deterministic.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

pub mod driver;

use easy_zone::{Preset, ZoneConfig};

/// A workload template (what to run) + its policy knobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workload {
    pub name: String,
    /// argv of the replica (the spawn target is the zone's service; the
    /// driver maps this onto `zoned` `OP_SPAWN` + argv env).
    pub argv: Vec<String>,
    pub env: Vec<String>,
    pub desired: u32,
    /// Capability mask the zone must provide.
    pub req_caps: u64,
    /// Per-replica memory quota (pages).
    pub quota_mem: u32,
    /// Cluster-wide replica cap (0 = unlimited).
    pub quota_max: u32,
    /// Stop restarting an exiting replica after this many restarts (0 = no cap).
    pub max_restarts: u32,
    pub generation: u32,
    pub replicas: Vec<Replica>,
    /// Set when the last reconcile hit a quota/placement limit.
    pub quota_rejected: bool,
    /// Count of replicas that exhausted `max_restarts`.
    pub unhealthy: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replica {
    pub id: u64,
    pub zone: u8,
    pub restarts: u32,
    pub exited: bool,
}

impl Workload {
    pub fn new(name: &str, argv: &[&str], desired: u32) -> Self {
        Workload {
            name: name.to_string(),
            argv: argv.iter().map(|s| s.to_string()).collect(),
            env: Vec::new(), desired, req_caps: 0, quota_mem: 0, quota_max: 0,
            max_restarts: 0, generation: 0, replicas: Vec::new(),
            quota_rejected: false, unhealthy: 0,
        }
    }
    pub fn with_caps(mut self, caps: u64) -> Self { self.req_caps = caps; self }
    pub fn with_quota_mem(mut self, pages: u32) -> Self { self.quota_mem = pages; self }
    pub fn with_quota_max(mut self, n: u32) -> Self { self.quota_max = n; self }
    pub fn with_max_restarts(mut self, n: u32) -> Self { self.max_restarts = n; self }
    pub fn with_env(mut self, env: &[&str]) -> Self { self.env = env.iter().map(|s| s.to_string()).collect(); self }

    /// Live replica count.
    pub fn running(&self) -> u32 { self.replicas.iter().filter(|r| !r.exited).count() as u32 }
    /// Total restarts across replicas.
    pub fn restarts(&self) -> u32 { self.replicas.iter().map(|r| r.restarts).sum() }
}

/// The side effects the policy needs (implemented over `zoned` in ring 3,
/// mocked in host tests).
pub trait Spawner {
    /// Spawn a replica (returns its pid/handle); `None` when refused.
    fn spawn(&mut self, w: &Workload) -> Option<u64>;
    /// True while the replica is alive.
    fn alive(&mut self, id: u64) -> bool;
    /// Kill a replica (best effort).
    fn kill(&mut self, id: u64);
}

/// The set of zones available for placement.
#[derive(Clone, Debug, Default)]
pub struct ZoneTable {
    pub zones: Vec<ZoneConfig>,
}

impl ZoneTable {
    pub fn new(zones: Vec<ZoneConfig>) -> Self { ZoneTable { zones } }
    pub fn len(&self) -> usize { self.zones.len() }
    pub fn is_empty(&self) -> bool { self.zones.is_empty() }

    /// The zones to try, in placement order (rotation from `replica_index`),
    /// without the caps/memory filter — the IPC driver asks `zoned` and falls
    /// through to the next zone on error. Used by the ring-3 driver.
    pub fn order_for(&self, _w: &Workload, replica_index: usize) -> Vec<u8> {
        let n = self.zones.len();
        (0..n).map(|k| ((replica_index + k) % n) as u8).collect()
    }

    /// Choose a zone for a replica: rotate by `replica_index`; the zone must
    /// satisfy the capability mask and its memory limit (replicas * quota_mem
    /// in pages, 0 = unlimited) must fit.
    pub fn place(&self, w: &Workload, replica_index: usize) -> Option<u8> {
        let n = self.zones.len();
        if n == 0 { return None; }
        for k in 0..n {
            let zi = (replica_index + k) % n;
            let z = &self.zones[zi];
            if w.req_caps != 0 && (z.caps & w.req_caps) != w.req_caps { continue; }
            if z.mem_limit != 0 {
                let used = w.replicas.iter().filter(|r| !r.exited && r.zone as usize == zi).count() as u32
                    * core::cmp::max(w.quota_mem, 1);
                if used + core::cmp::max(w.quota_mem, 1) > z.mem_limit { continue; }
            }
            return Some(zi as u8);
        }
        None
    }
}

/// Reconcile a workload towards its desired replica count (one desired slot is
/// either a live replica or a reaped replica that is waiting to be restarted):
///   * reap replicas whose process is gone (`Spawner::alive` false);
///   * scale down excess live replicas (kill + mark exited);
///   * scale up: for each desired slot that is not live, either restart a
///     restartable exited replica (`restarts < max_restarts`, restarts += 1)
///     or spawn a new replica; honour `quota_max` and the zone table's
///     caps/memory. A replica that already reached `max_restarts` is marked
///     `unhealthy`: its slot stays occupied (exited) and is NOT replaced by a
///     new replica (it will only be revived by a template rollout / stop).
/// Returns the live replica count after reconciliation.
pub fn reconcile(w: &mut Workload, table: &ZoneTable, sp: &mut dyn Spawner) -> u32 {
    // 1) reap dead replicas.
    for r in w.replicas.iter_mut() {
        if !r.exited && r.id != 0 && !sp.alive(r.id) {
            sp.kill(r.id);
            r.exited = true;
            r.id = 0;
        }
    }
    // 2) scale down: kill live replicas beyond desired (newest first).
    let mut live = w.running();
    if live > w.desired {
        let mut to_kill = live - w.desired;
        for r in w.replicas.iter_mut().rev() {
            if to_kill == 0 { break; }
            if !r.exited {
                sp.kill(r.id);
                r.exited = true;
                r.id = 0;
                to_kill -= 1;
            }
        }
        live = w.running();
    }
    // 3) unhealthy count: exited replicas that exhausted max_restarts.
    let exhausted = |r: &Replica| w.max_restarts != 0 && r.exited && r.restarts >= w.max_restarts;
    w.unhealthy = w.replicas.iter().filter(|r| exhausted(r)).count() as u32;
    // 4) scale up: desired slots = live + unhealthy (an unhealthy replica owns
    // its desired slot; it is not replaced by a new replica until a rollout).
    w.quota_rejected = false;
    let mut need = w.desired.saturating_sub(live.saturating_add(w.unhealthy));
    let mut guard = 0u32;
    while need > 0 && guard < 64 {
        guard += 1;
        // Prefer restarting a restartable exited replica; an exhausted one
        // keeps its slot (unhealthy, skipped). If none is restartable, a new
        // replica fills the slot.
        let slot = w.replicas.iter().position(|r| r.exited && !exhausted(r));
        let restart = slot.is_some();
        if w.quota_max != 0 && live >= w.quota_max {
            w.quota_rejected = true;
            break;
        }
        let zi = match table.place(w, live as usize) {
            Some(z) => z,
            None => { w.quota_rejected = true; break; }
        };
        match sp.spawn(w) {
            Some(id) => {
                if let Some(si) = slot {
                    let r = &mut w.replicas[si];
                    r.id = id; r.exited = false; r.restarts += 1; r.zone = zi;
                } else {
                    w.replicas.push(Replica { id, zone: zi, restarts: 0, exited: false });
                }
                let _ = restart;
                live += 1;
                need -= 1;
            }
            None => break,
        }
    }
    w.unhealthy = w.replicas.iter().filter(|r| exhausted(r)).count() as u32;
    live
}

/// Apply a new template: if argv/env changed, kill all live replicas and bump
/// the generation (rollout); then reconcile. Returns the new generation.
pub fn apply(w: &mut Workload, argv: &[&str], env: &[&str], desired: u32,
             table: &ZoneTable, sp: &mut dyn Spawner) -> u32 {
    let new_argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
    let new_env: Vec<String> = env.iter().map(|s| s.to_string()).collect();
    let rotation = w.argv != new_argv || w.env != new_env;
    w.desired = desired;
    if rotation {
        // A template change is a fresh deployment: kill live replicas and
        // reset the restart budget (unhealthy replicas get revived).
        for r in w.replicas.iter_mut() {
            if !r.exited { sp.kill(r.id); r.exited = true; r.id = 0; }
            r.restarts = 0;
        }
        w.argv = new_argv;
        w.env = new_env;
        w.generation += 1;
    }
    let _ = reconcile(w, table, sp);
    w.generation
}

/// Stop every replica (keeps the workload record).
pub fn stop(w: &mut Workload, sp: &mut dyn Spawner) {
    for r in w.replicas.iter_mut() {
        if !r.exited { sp.kill(r.id); r.exited = true; r.id = 0; }
    }
}

/// Pack the status word (same layout as the orchestrator protocol):
/// bits 0..16 = running, 16..32 = desired, 32..48 = restarts, 48..64 = generation.
pub fn pack_status(w: &Workload) -> u64 {
    (w.running() as u64 & 0xffff)
        | ((w.desired as u64 & 0xffff) << 16)
        | ((w.restarts() as u64 & 0xffff) << 32)
        | ((w.generation as u64 & 0xffff) << 48)
}

/// A zone's VM backend status for the policy: the zone's preset is `vm` and
/// the plan created a VM (`vm.guest_pages > 0`).
pub fn is_vm_zone(z: &ZoneConfig) -> bool {
    z.preset == Preset::Vm && z.vm.as_ref().map(|v| v.guest_pages > 0).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockSpawner { next: u64, alive: Vec<u64> }
    impl MockSpawner {
        fn new() -> Self { MockSpawner { next: 100, alive: Vec::new() } }
        fn die(&mut self, id: u64) { self.alive.retain(|&x| x != id); }
    }
    impl Spawner for MockSpawner {
        fn spawn(&mut self, _w: &Workload) -> Option<u64> {
            let id = self.next; self.next += 1; self.alive.push(id); Some(id)
        }
        fn alive(&mut self, id: u64) -> bool { self.alive.contains(&id) }
        fn kill(&mut self, id: u64) { self.alive.retain(|&x| x != id); }
    }

    fn table() -> ZoneTable {
        ZoneTable::new(vec![
            ZoneConfig::core("z0").with_caps(0b11).with_mem_limit(8),
            ZoneConfig::core("z1").with_caps(0b11).with_mem_limit(8),
            ZoneConfig::core("z2").with_caps(0b01).with_mem_limit(2),
        ])
    }

    #[test]
    fn placement_filters_caps_and_memory() {
        let t = table();
        // needs cap bit 2 -> only z0/z1
        let w = Workload::new("w", &["svc"], 1).with_caps(0b10);
        assert!(matches!(t.place(&w, 0), Some(0) | Some(1)));
        assert_eq!(t.place(&w, 2), Some(0)); // z2 lacks cap bit 2
        // needs 2 pages -> z2 has 2, fits once
        let w2 = Workload::new("w2", &["svc"], 1).with_quota_mem(2).with_caps(0b01);
        assert_eq!(t.place(&w2, 2), Some(2));
    }

    #[test]
    fn reconcile_scales_and_reaps() {
        let t = table();
        let mut sp = MockSpawner::new();
        let mut w = Workload::new("w", &["svc"], 3);
        assert_eq!(reconcile(&mut w, &t, &mut sp), 3);
        assert_eq!(w.replicas.len(), 3);
        // one replica dies -> reaped and replaced (restart count 1)
        let dead = w.replicas[1].id;
        sp.die(dead);
        assert_eq!(reconcile(&mut w, &t, &mut sp), 3);
        assert_eq!(w.restarts(), 1);
        // scale down to 1
        w.desired = 1;
        assert_eq!(reconcile(&mut w, &t, &mut sp), 1);
        assert_eq!(w.replicas.iter().filter(|r| !r.exited).count(), 1);
    }

    #[test]
    fn quota_max_rejects() {
        let t = table();
        let mut sp = MockSpawner::new();
        let mut w = Workload::new("w", &["svc"], 5).with_quota_max(2);
        assert_eq!(reconcile(&mut w, &t, &mut sp), 2);
        assert!(w.quota_rejected);
    }

    #[test]
    fn max_restarts_marks_unhealthy() {
        let t = table();
        let mut sp = MockSpawner::new();
        let mut w = Workload::new("w", &["svc"], 1).with_max_restarts(1);
        assert_eq!(reconcile(&mut w, &t, &mut sp), 1);
        let id = w.replicas[0].id;
        sp.die(id);
        assert_eq!(reconcile(&mut w, &t, &mut sp), 1); // restart 1 (allowed)
        let id2 = w.replicas[0].id;
        sp.die(id2);
        assert_eq!(reconcile(&mut w, &t, &mut sp), 0); // restarts >= max -> unhealthy, not restarted
        assert_eq!(w.unhealthy, 1);
    }

    #[test]
    fn rollout_revives_unhealthy() {
        let t = table();
        let mut sp = MockSpawner::new();
        let mut w = Workload::new("w", &["svc"], 1).with_max_restarts(0 + 1);
        assert_eq!(reconcile(&mut w, &t, &mut sp), 1);
        let id = w.replicas[0].id;
        sp.die(id);
        assert_eq!(reconcile(&mut w, &t, &mut sp), 1);
        let id2 = w.replicas[0].id;
        sp.die(id2);
        assert_eq!(reconcile(&mut w, &t, &mut sp), 0);
        assert_eq!(w.unhealthy, 1);
        // a new template gives a fresh restart budget
        let g = apply(&mut w, &["svc", "v2"], &[], 1, &t, &mut sp);
        assert_eq!(g, 1);
        // the revived replica starts with a fresh restart count (0), then the
        // next restart is its first one (1).
        assert_eq!(reconcile(&mut w, &t, &mut sp), 1);
        assert_eq!(w.unhealthy, 0);
        assert_eq!(w.restarts(), 1);
    }

    #[test]
    fn rollout_bumps_generation_and_restarts() {
        let t = table();
        let mut sp = MockSpawner::new();
        let mut w = Workload::new("w", &["svc", "v1"], 2);
        let _ = reconcile(&mut w, &t, &mut sp);
        let g = apply(&mut w, &["svc", "v2"], &[], 2, &t, &mut sp);
        assert_eq!(g, 1);
        assert_eq!(w.argv, vec!["svc".to_string(), "v2".to_string()]);
        assert_eq!(reconcile(&mut w, &t, &mut sp), 2);
        // applying the same template does not bump the generation
        assert_eq!(apply(&mut w, &["svc", "v2"], &[], 2, &t, &mut sp), 1);
    }

    #[test]
    fn stop_and_status() {
        let t = table();
        let mut sp = MockSpawner::new();
        let mut w = Workload::new("w", &["svc"], 2);
        let _ = reconcile(&mut w, &t, &mut sp);
        stop(&mut w, &mut sp);
        assert_eq!(w.running(), 0);
        let s = pack_status(&w);
        assert_eq!(s & 0xffff, 0);
        assert_eq!((s >> 16) & 0xffff, 2);
    }

    #[test]
    fn vm_zone_detection() {
        assert!(is_vm_zone(&ZoneConfig::vm("v", 1)));
        assert!(!is_vm_zone(&ZoneConfig::core("c")));
        assert!(!is_vm_zone(&ZoneConfig::service("s", "linux")));
    }
}
