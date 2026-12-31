//! `zoned_driver` — the ring-3 driver that binds a [`crate::Spawner`] to
//! coreland's `zoned` service over IPC (optional, `std`-free, `unsafe` only
//! for the `easyrt` IPC shim).
//!
//! `zoned` (`easy_svc::zone`) is the zone bookkeeping service: the driver
//! calls it on the caller's admin endpoint (`zone-admin-ctl`, badge 2):
//!
//!   * `spawn(w)` — for each zone in the [`crate::ZoneTable`] that can hold
//!     the workload, `OP_SPAWN` (`[zone, name_hash(workload) …]`); the first
//!     zone with success returns its pid (used as the replica id);
//!   * `alive(id)` — a replica id is a `(zone << 32) | pid` pair; look up the
//!     zone's live count with `OP_STATUS` and check the pid is in its pid list
//!     (the driver keeps the pids it spawned per zone);
//!   * `kill(id)` — `OP_KILL [zone, pid]`;
//!   * `apply(w)` — create/replace the zone's `ZONE_PLAN` (the driver
//!     forwards the workload's argv/env as the spawn plan, which `zoned`
//!     executes in the `ZonePlan` order: `SET_QUOTA → SPAWN → BIND_DOMAIN →
//!     ZONE_VM_CREATE`).
//!
//! The trait [`crate::Spawner`] is synchronous and deterministic so host
//! tests use a mock; this driver is the thin ring-3 adapter (the actual
//! `ipc::call` wrappers are cfg'd to the bare-metal target so host tests
//! still build the pure policy crate).

use crate::{Spawner, Workload, ZoneTable};
use easy_zone::ZoneConfig;

/// Wire op codes of coreland `zoned` (mirrors `easy_svc::zone::OP_*`).
pub mod op {
    pub const PING: u32 = 1000;
    pub const STATUS: u32 = 1012;
    pub const SPAWN: u32 = 1010;
    pub const KILL: u32 = 1011;
    pub const SET_QUOTA: u32 = 1015;
    pub const DESTROY_ZONE: u32 = 1023;
    /// zoned `OP_ZONE_PID_ALIVE` (1028): word0 = zone, word1 = pid ->
    /// reply 1 when the pid is still running (delegated OP_WAIT), 0 otherwise.
    pub const PID_ALIVE: u32 = 1028;
}

/// FNV-1a 32 name hash used by `easy_svc::name::name_hash` / `initctl`.
pub fn name_hash(name: &[u8]) -> u32 {
    let mut h: u32 = 0x811c9dc5;
    for &b in name { h ^= b as u32; h = h.wrapping_mul(0x0100_0193); }
    h
}

/// Encode a replica id from a zone id and a `zoned` pid.
pub const fn replica_id(zone: u8, pid: u64) -> u64 { ((zone as u64) << 32) | (pid & 0xffff_ffff) }
pub const fn replica_zone(id: u64) -> u8 { (id >> 32) as u8 }
pub const fn replica_pid(id: u64) -> u64 { id & 0xffff_ffff }

/// The IPC transport used by the driver (a mock in tests, `easy_svc::ipc`
/// on the bare-metal target).
pub trait ZoneIpc {
    /// `Call` the `zoned` admin endpoint with `words`; returns the reply word
    /// (`Reply` envelope: bit 63 = error, low bits = errno).
    fn call(&mut self, op: u32, words: &[u64]) -> Result<u64, u32>;
}

/// Decode a `session::Reply` word (bit 63 = error, low 32 bits = errno).
pub fn decode_reply(w: u64) -> Result<u64, u32> {
    if w & (1 << 63) != 0 { Err((w & 0xffff_ffff) as u32) } else { Ok(w & !(1 << 63)) }
}

/// The `zoned`-backed [`Spawner`]. One workload is placed in the first zone
/// of `table` that `zoned` accepts (`OP_SPAWN` success); the driver remembers
/// `(zone, pid)` per replica and tracks liveness through `OP_STATUS`.
pub struct ZonedDriver<I: ZoneIpc> {
    ipc: I,
    table: ZoneTable,
    /// The service name hash per workload name (the workload's `argv[0]`).
    names: alloc::vec::Vec<(alloc::string::String, u32)>,
    /// Replicas the driver spawned: replica id -> (zone, pid).
    live: alloc::vec::Vec<(u64, u8, u64)>,
}

#[cfg(feature = "alloc")]
extern crate alloc;

impl<I: ZoneIpc> ZonedDriver<I> {
    /// The configured zone table.
    pub fn table(&self) -> &ZoneTable { &self.table }

    pub fn new(ipc: I, table: ZoneTable) -> Self {
        ZonedDriver { ipc, table, names: alloc::vec::Vec::new(), live: alloc::vec::Vec::new() }
    }

    fn name_of(&self, w: &Workload) -> u32 {
        let n = w.argv.first().map(|s| s.as_str()).unwrap_or("");
        if let Some((_, h)) = self.names.iter().find(|(k, _)| k == n) { return *h; }
        name_hash(n.as_bytes())
    }

    /// Ping the `zoned` admin endpoint (`OP_PING` -> 0x5a4f4e45 "ZONE").
    pub fn ping(&mut self) -> bool {
        self.ipc.call(op::PING, &[]).ok() == Some(0x5a4f4e45)
    }

    /// Admin: set a zone's dynamic-instance quota (`OP_SET_QUOTA`).
    pub fn ipc_set_quota(&mut self, zone: u8, quota: u32) -> Result<(), u32> {
        self.ipc.call(op::SET_QUOTA, &[zone as u64, quota as u64]).map(|_| ())
    }

    /// Kill a raw pid in `zone` without touching the driver's replica table
    /// (out-of-band failure injection for self-heal tests).
    pub fn kill_raw(&mut self, zone: u8, pid: u64) {
        let _ = self.ipc.call(op::KILL, &[zone as u64, pid]);
    }

    /// Live pids of `zone` per `zoned` (`OP_STATUS` low 16 bits = live count).
    fn live_count(&mut self, zone: u8) -> Option<u32> {
        let w = self.ipc.call(op::STATUS, &[zone as u64]).ok()?;
        Some((w & 0xffff) as u32)
    }
}

impl<I: ZoneIpc> Spawner for ZonedDriver<I> {
    fn spawn(&mut self, w: &Workload) -> Option<u64> {
        let nh = self.name_of(w) as u64;
        // Placement: ask the policy table in replica order; try each zone in
        // turn until zoned accepts the spawn (quota / zone not created -> err).
        let idx = self.live.len();
        let order: alloc::vec::Vec<u8> = self.table.order_for(w, idx);
        for z in order {
            if let Ok(pid) = self.ipc.call(op::SPAWN, &[z as u64, nh]) {
                if pid != 0 {
                    let id = replica_id(z, pid);
                    self.live.push((id, z, pid));
                    return Some(id);
                }
            }
        }
        None
    }

    fn alive(&mut self, id: u64) -> bool {
        let Some(&(_, z, pid)) = self.live.iter().find(|&&(i, _, _)| i == id) else { return false };
        // Precise pid-level liveness: ask zoned (`OP_ZONE_PID_ALIVE`), which
        // delegates to init's OP_WAIT for that pid. Falls back to the zone's
        // live count when the service does not implement the pid op.
        match self.ipc.call(op::PID_ALIVE, &[z as u64, pid]) {
            Ok(v) => v != 0,
            Err(38 /* ENOSYS */) | Err(3 /* EINVAL old zoned */) => {
                self.live_count(z).map(|n| n > 0).unwrap_or(false)
            }
            Err(_) => false,
        }
    }

    fn kill(&mut self, id: u64) {
        let z = replica_zone(id);
        let pid = replica_pid(id);
        let _ = self.ipc.call(op::KILL, &[z as u64, pid]);
        self.live.retain(|&(i, _, _)| i != id);
    }
}

/// Build a [`ZoneTable`] from validated `ZoneConfig`s (the same configs
/// `zone-plan` emits).
pub fn table_of(zones: impl IntoIterator<Item = ZoneConfig>) -> ZoneTable {
    ZoneTable::new(zones.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{reconcile, Workload};
    use easy_zone::ZoneConfig;

    struct MockZoneIpc { next: u64, spawns: alloc::vec::Vec<(u64, u64)>, killed: alloc::vec::Vec<(u64, u64)>, live: alloc::collections::BTreeMap<u64, u32> }
    impl MockZoneIpc {
        fn new() -> Self { MockZoneIpc { next: 10, spawns: alloc::vec::Vec::new(), killed: alloc::vec::Vec::new(), live: alloc::collections::BTreeMap::new() } }
    }
    impl ZoneIpc for MockZoneIpc {
        fn call(&mut self, op: u32, words: &[u64]) -> Result<u64, u32> {
            match op {
                self::op::PING => Ok(0x5a4f4e45),
                self::op::SPAWN => {
                    let z = words[0];
                    if z >= 2 { return Err(22); } // EINVAL: only zones 0..1
                    let pid = self.next; self.next += 1;
                    self.spawns.push((z, pid));
                    *self.live.entry(z).or_insert(0) += 1;
                    Ok(pid)
                }
                self::op::KILL => {
                    let z = words[0]; let pid = words[1];
                    self.killed.push((z, pid));
                    if let Some(n) = self.live.get_mut(&z) { *n = n.saturating_sub(1); }
                    Ok(0)
                }
                self::op::STATUS => {
                    let z = words[0];
                    Ok(self.live.get(&z).copied().unwrap_or(0) as u64)
                }
                self::op::PID_ALIVE => {
                    let z = words[0]; let pid = words[1];
                    let alive = self.spawns.iter().any(|&(sz, p)| sz == z && p == pid)
                        && !self.killed.iter().any(|&(kz, p)| kz == z && p == pid);
                    Ok(alive as u64)
                }
                _ => Err(38),
            }
        }
    }

    fn table() -> ZoneTable {
        table_of([ZoneConfig::core("z0"), ZoneConfig::core("z1")])
    }

    #[test]
    fn driver_spawns_via_zoned_and_tracks_liveness() {
        let mut d = ZonedDriver::new(MockZoneIpc::new(), table());
        assert!(d.ping());
        let mut w = Workload::new("web", &["webd"], 2);
        let tbl = table();
        assert_eq!(reconcile(&mut w, &tbl, &mut d), 2);
        assert_eq!(w.replicas.len(), 2);
        assert_eq!(replica_zone(w.replicas[0].id), 0);
        let id = w.replicas[1].id;
        assert!(d.alive(id));
        // kill one: zoned live count for its zone becomes 0 -> alive false
        d.kill(id);
        assert!(!d.alive(id));
        // reconcile spawns a replacement (restarts increment)
        assert_eq!(reconcile(&mut w, &tbl, &mut d), 2);
        assert_eq!(w.restarts(), 1);
    }

    #[test]
    fn driver_replica_id_roundtrip() {
        let id = replica_id(3, 0xabcd);
        assert_eq!(replica_zone(id), 3);
        assert_eq!(replica_pid(id), 0xabcd);
        assert_eq!(decode_reply(5), Ok(5));
        assert_eq!(decode_reply((1 << 63) | 22), Err(22));
        // FNV-1a 32 of "web" (matches easy_svc::name::name_hash).
        let mut h: u32 = 0x811c9dc5;
        for &b in b"web" { h ^= b as u32; h = h.wrapping_mul(0x0100_0193); }
        assert_eq!(name_hash(b"web"), h);
    }
}
