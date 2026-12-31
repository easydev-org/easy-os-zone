//! easy-zone — the **zone policy / configuration model** for easyos.
//!
//! A zone is a ring-3 isolation boundary (capability isolation + its own
//! address space + a supervised subtree); the kernel only provides mechanisms
//! (TCB/VSpace/Frame/Endpoint/Notification) and coreland provides the zone
//! bookkeeping service (`zoned`: quota, pid ownership, generation, spawn/kill
//! delegation, DMA-domain binding, zone VM binding).
//!
//! What a zone *contains* is policy, and this crate is that policy layer:
//!
//!   * [`Preset`] — four convenience presets:
//!       - `bare`    : shares no coreland service (only kernel mechanisms; the
//!                     zone brings its own services);
//!       - `core`    : shares coreland services (vfsd/netd/displayd/timerd/
//!                     memd/stored/named/platformd);
//!       - `service` : core + an ABI translation server
//!                     (`unixulator` linux / `darwulator` darwin /
//!                     `windulator` windows / `andrulator` android) — a
//!                     "container" in the classic sense;
//!       - `vm`      : core + `vmmd` (the seL4 VCPU ABI) running a guest.
//!     Presets are **not** hard-coded types: [`ZoneConfig`] is a plain record
//!     and every field can be overridden (e.g. share only `netd` + `displayd`,
//!     or use a private `vfsd`), so "partially shared coreland" is just a
//!     `shared` list.
//!   * [`DisplayAlloc`] — per-zone display assignment: a scanout head of the
//!     shared `displayd` (`1..=4` heads) or a dedicated `displayd` instance.
//!   * [`ZonePlan`] — a validated zone description plus the ordered list of
//!     `zoned` operations (`OP_SPAWN`, `OP_SET_QUOTA`, `OP_BIND_DOMAIN`,
//!     `OP_ZONE_VM_CREATE`, `OP_DESTROY_ZONE`, ...) that realize it.
//!
//! The crate is `std`-less and pure data so it can be used both by host-side
//! planners (`zone-plan` binary / Nickel) and by ring-3 services.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

/// coreland service names a zone can share (`shared`).
pub const CORELAND_SERVICES: &[&str] = &[
    "vfsd", "imagefsd", "minixfsd", "stored", "netd", "displayd", "timerd",
    "memd", "named", "platformd", "consoled",
];

/// ABI translation servers selectable by the `service` preset.
pub const ABI_SERVERS: &[(&str, &str)] = &[
    ("linux", "unixulator"),
    ("darwin", "darwulator"),
    ("windows", "windulator"),
    ("android", "andrulator"),
];

/// The four convenience presets. A preset only fills defaults; the resulting
/// [`ZoneConfig`] can override any field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Preset {
    /// Only kernel mechanisms: no coreland service shared.
    Bare,
    /// Shares coreland services (vfsd/netd/displayd/timerd/memd/stored/...).
    Core,
    /// Core + an ABI translation server (linux/darwin/windows/android).
    Service,
    /// Core + `vmmd` running a guest.
    Vm,
}

impl Preset {
    pub fn as_str(self) -> &'static str {
        match self {
            Preset::Bare => "bare",
            Preset::Core => "core",
            Preset::Service => "service",
            Preset::Vm => "vm",
        }
    }
    pub fn parse(s: &str) -> Option<Preset> {
        match s {
            "bare" => Some(Preset::Bare),
            "core" => Some(Preset::Core),
            "service" | "container" | "linux" | "darwin" | "windows" | "android" => Some(Preset::Service),
            "vm" | "virtual-machine" => Some(Preset::Vm),
            _ => None,
        }
    }
}

/// Default coreland services shared by the `core`, `service` and `vm` presets.
pub const CORE_SHARED: &[&str] = &["vfsd", "netd", "displayd", "timerd", "memd", "named", "platformd"];

/// Per-zone display assignment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum DisplayAlloc {
    /// No display.
    None,
    /// A scanout head (`0..=3`) of the shared `displayd` (`heads` 1..=4).
    Head { head: u8 },
    /// A dedicated `displayd` instance owned by the zone (`heads` 1..=4).
    Dedicated { heads: u8 },
}

/// A service the zone starts (its own services, or a translation server).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneService {
    pub name: String,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub persist: bool,
}

impl ZoneService {
    pub fn new(name: &str) -> Self {
        ZoneService { name: name.to_string(), argv: Vec::new(), env: Vec::new(), persist: true }
    }
    pub fn argv(mut self, a: &[&str]) -> Self { self.argv = a.iter().map(|s| s.to_string()).collect(); self }
    pub fn env(mut self, e: &[&str]) -> Self { self.env = e.iter().map(|s| s.to_string()).collect(); self }
}

/// VM backend configuration (preset `vm`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmConfig {
    /// Guest RAM pages (1..=60, the vmmd `OP_VM_CREATE` argument).
    pub guest_pages: u16,
    /// Entry RIP of the guest image.
    pub entry_rip: u64,
}

impl Default for VmConfig {
    fn default() -> Self { VmConfig { guest_pages: 1, entry_rip: 0 } }
}

/// One zone's complete configuration. Every field can be set directly; the
/// presets only provide defaults.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneConfig {
    pub name: String,
    pub preset: Preset,
    /// coreland services shared with the zone (names from [`CORELAND_SERVICES`]).
    #[serde(default)]
    pub shared: Vec<String>,
    /// Services started inside the zone (translation server + the zone's own).
    #[serde(default)]
    pub services: Vec<ZoneService>,
    /// Display assignment.
    #[serde(default = "default_display")]
    pub display: DisplayAlloc,
    /// VM backend (preset `vm` only).
    #[serde(default)]
    pub vm: Option<VmConfig>,
    /// Dynamic-instance quota (`zoned` `OP_SET_QUOTA`, 0 = unlimited).
    #[serde(default)]
    pub quota: u32,
    /// Capability bitmask required by the zone's workloads (placement filter).
    #[serde(default)]
    pub caps: u64,
    /// Memory limit in 4 KiB pages (0 = unlimited).
    #[serde(default)]
    pub mem_limit: u32,
    /// DMA domains (PCI requester ids) bound to the zone (`OP_BIND_DOMAIN`).
    #[serde(default)]
    pub dma_rids: Vec<u16>,
}

fn default_display() -> DisplayAlloc { DisplayAlloc::None }

impl ZoneConfig {
    /// A `bare` zone: only kernel mechanisms, no shared coreland service.
    pub fn bare(name: &str) -> Self {
        ZoneConfig {
            name: name.to_string(), preset: Preset::Bare, shared: Vec::new(),
            services: Vec::new(), display: DisplayAlloc::None, vm: None,
            quota: 0, caps: 0, mem_limit: 0, dma_rids: Vec::new(),
        }
    }
    /// A `core` zone: shares the default coreland services.
    pub fn core(name: &str) -> Self {
        ZoneConfig {
            shared: CORE_SHARED.iter().map(|s| s.to_string()).collect(),
            ..ZoneConfig::bare(name)
        }
        .with_preset(Preset::Core)
    }
    /// A `service` zone (container): core + an ABI translation server.
    /// `abi` is one of `linux` / `darwin` / `windows` / `android`; an unknown
    /// ABI falls back to `linux` (`unixulator`).
    pub fn service(name: &str, abi: &str) -> Self {
        let server = abi_server(abi);
        ZoneConfig {
            services: vec![ZoneService::new(server)],
            ..ZoneConfig::core(name)
        }
        .with_preset(Preset::Service)
    }
    /// A `vm` zone: core + `vmmd` with a guest.
    pub fn vm(name: &str, guest_pages: u16) -> Self {
        ZoneConfig {
            vm: Some(VmConfig { guest_pages: guest_pages.max(1), entry_rip: 0 }),
            ..ZoneConfig::core(name)
        }
        .with_preset(Preset::Vm)
    }
    fn with_preset(mut self, p: Preset) -> Self { self.preset = p; self }

    /// Override the shared coreland service list (e.g. partial sharing).
    pub fn share(mut self, names: &[&str]) -> Self {
        self.shared = names.iter().map(|s| s.to_string()).collect();
        self
    }
    /// Add a service started inside the zone.
    pub fn with_service(mut self, svc: ZoneService) -> Self { self.services.push(svc); self }
    /// Assign a scanout head of the shared displayd.
    pub fn with_head(mut self, head: u8) -> Self { self.display = DisplayAlloc::Head { head }; self }
    /// Assign a dedicated displayd instance to the zone.
    pub fn with_dedicated_display(mut self, heads: u8) -> Self {
        self.display = DisplayAlloc::Dedicated { heads };
        self
    }
    pub fn with_quota(mut self, quota: u32) -> Self { self.quota = quota; self }
    pub fn with_caps(mut self, caps: u64) -> Self { self.caps = caps; self }
    pub fn with_mem_limit(mut self, pages: u32) -> Self { self.mem_limit = pages; self }
    pub fn with_dma(mut self, rid: u16) -> Self { self.dma_rids.push(rid); self }

    /// True when the zone shares at least one coreland service.
    pub fn shares_coreland(&self) -> bool { !self.shared.is_empty() }

    /// The backend kind implied by the config (for display/diagnostics).
    pub fn backend(&self) -> &'static str {
        if self.vm.is_some() { "vm" }
        else if self.services.iter().any(|s| ABI_SERVERS.iter().any(|(_, srv)| *srv == s.name)) { "service" }
        else if self.shares_coreland() { "core" }
        else { "bare" }
    }

    /// Validate the zone configuration against the model:
    ///   * name non-empty, unique-ish (ASCII);
    ///   * shared names are known coreland services;
    ///   * a `bare` preset must not share coreland (it may still list own services);
    ///   * a `service` preset must start an ABI server;
    ///   * a `vm` preset must have a VM config with 1..=60 guest pages;
    ///   * display head must be 0..=3; dedicated heads 1..=4;
    ///   * dma rids non-zero; quota/mem within sane bounds.
    pub fn validate(&self) -> Result<(), String> {
        if self.name.is_empty() { return Err("zone name is empty".into()); }
        if self.name.len() > 64 { return Err("zone name longer than 64 bytes".into()); }
        if !self.name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.') {
            return Err(format!("zone name has invalid characters: {}", self.name));
        }
        for s in &self.shared {
            if !CORELAND_SERVICES.contains(&s.as_str()) {
                return Err(format!("unknown shared coreland service: {}", s));
            }
        }
        if self.preset == Preset::Bare && self.shares_coreland() {
            return Err("bare preset must not share coreland services".into());
        }
        if self.preset == Preset::Service && !self.services.iter().any(|s| ABI_SERVERS.iter().any(|(_, srv)| *srv == s.name)) {
            return Err("service preset needs an ABI server (unixulator/darwulator/windulator/andrulator)".into());
        }
        if self.preset == Preset::Vm {
            match &self.vm {
                Some(v) if (1..=60).contains(&v.guest_pages) => {}
                Some(v) => return Err(format!("vm guest_pages out of range: {}", v.guest_pages)),
                None => return Err("vm preset needs a vm config".into()),
            }
        }
        match self.display {
            DisplayAlloc::None => {}
            DisplayAlloc::Head { head } if head <= 3 => {}
            DisplayAlloc::Head { head } => return Err(format!("display head out of range: {}", head)),
            DisplayAlloc::Dedicated { heads } if (1..=4).contains(&heads) => {}
            DisplayAlloc::Dedicated { heads } => return Err(format!("dedicated display heads out of range: {}", heads)),
        }
        if self.dma_rids.iter().any(|&r| r == 0) {
            return Err("dma rid 0 is invalid".into());
        }
        Ok(())
    }

    /// Serialize to a compact JSON string (the zone manifest fragment).
    #[cfg(feature = "std")]
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
    /// Parse a zone manifest fragment from JSON.
    #[cfg(feature = "std")]
    pub fn from_json(s: &str) -> Result<ZoneConfig, String> {
        serde_json::from_str(s).map_err(|e| format!("zone json: {}", e))
    }
}

/// Resolve an ABI name to its translation server (`unixulator` fallback).
pub fn abi_server(abi: &str) -> &'static str {
    ABI_SERVERS.iter().find(|(a, _)| *a == abi).map(|(_, s)| *s).unwrap_or("unixulator")
}

/// One `zoned` operation: `(op, words)` (see `easy_svc::zone::OP_*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZoneOp {
    pub op: u32,
    pub words: Vec<u64>,
}

/// Wire op codes of the coreland `zoned` service (mirrors `easy_svc::zone`).
pub mod op {
    pub const PING: u32 = 1000;
    pub const STATUS: u32 = 1012;
    pub const SPAWN: u32 = 1010;
    pub const KILL: u32 = 1011;
    pub const SET_QUOTA: u32 = 1015;
    pub const BIND_DOMAIN: u32 = 1022;
    pub const DESTROY_ZONE: u32 = 1023;
    pub const ZONE_VM_CREATE: u32 = 1024;
    pub const ZONE_VM_RUN: u32 = 1025;
    pub const ZONE_VM_DESTROY: u32 = 1026;
}

/// A validated zone plus the `zoned` operations that realize it.
pub struct ZonePlan {
    pub cfg: ZoneConfig,
    pub zone_id: u8,
}

impl ZonePlan {
    /// Validate `cfg` and build the plan for zone index `zone_id` (0..=7, the
    /// `zoned` `MAX_ZONES`).
    pub fn new(zone_id: u8, cfg: ZoneConfig) -> Result<ZonePlan, String> {
        if zone_id >= 8 { return Err(format!("zone id out of range: {}", zone_id)); }
        cfg.validate()?;
        Ok(ZonePlan { cfg, zone_id })
    }

    /// The ordered `zoned` operations to create the zone:
    ///   1. `OP_SET_QUOTA` (if quota != 0);
    ///   2. `OP_SPAWN` per service (name hash in word1, zone in word0);
    ///   3. `OP_BIND_DOMAIN` per DMA rid;
    ///   4. `OP_ZONE_VM_CREATE` for the vm backend (guest pages).
    pub fn create_ops(&self) -> Vec<ZoneOp> {
        let z = self.zone_id as u64;
        let mut out = Vec::new();
        if self.cfg.quota != 0 {
            out.push(ZoneOp { op: op::SET_QUOTA, words: vec![z, self.cfg.quota as u64] });
        }
        for s in &self.cfg.services {
            out.push(ZoneOp { op: op::SPAWN, words: vec![z, name_hash(s.name.as_bytes()) as u64] });
        }
        for &rid in &self.cfg.dma_rids {
            out.push(ZoneOp { op: op::BIND_DOMAIN, words: vec![z, rid as u64] });
        }
        if let Some(v) = &self.cfg.vm {
            out.push(ZoneOp { op: op::ZONE_VM_CREATE, words: vec![z, v.guest_pages as u64] });
        }
        out
    }

    /// The ordered `zoned` operations to destroy the zone (VM + DMA domains +
    /// pids are torn down by `zoned` `OP_DESTROY_ZONE`).
    pub fn destroy_ops(&self) -> Vec<ZoneOp> {
        vec![ZoneOp { op: op::DESTROY_ZONE, words: vec![self.zone_id as u64] }]
    }

    /// Run the zone's VM (`OP_ZONE_VM_RUN`), if it has one.
    pub fn vm_run_ops(&self) -> Vec<ZoneOp> {
        match &self.cfg.vm {
            Some(v) => vec![ZoneOp { op: op::ZONE_VM_RUN, words: vec![self.zone_id as u64, v.entry_rip] }],
            None => Vec::new(),
        }
    }
}

/// FNV-1a 32 name hash used by `easy_svc::name::name_hash` / `initctl`.
pub fn name_hash(name: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in name {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Display plan: allocate scanout heads to zones over one shared displayd
/// (or mark a zone as owning a dedicated instance). `heads` is 1..=4.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayPlan {
    pub heads: u8,
    pub assigned: Vec<(u8, u8)>, // (zone_id, head)
}

impl DisplayPlan {
    pub fn new(heads: u8) -> Self { DisplayPlan { heads: heads.clamp(1, 4), assigned: Vec::new() } }
    /// Allocate the next free head to `zone_id`; `None` when all heads are used.
    pub fn allocate(&mut self, zone_id: u8) -> Option<u8> {
        for h in 0..self.heads {
            if !self.assigned.iter().any(|&(_, x)| x == h) {
                self.assigned.push((zone_id, h));
                return Some(h);
            }
        }
        None
    }
    /// The head assigned to `zone_id` (if any).
    pub fn head_of(&self, zone_id: u8) -> Option<u8> {
        self.assigned.iter().find(|&&(z, _)| z == zone_id).map(|&(_, h)| h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_fill_defaults() {
        let b = ZoneConfig::bare("zone-bare");
        assert_eq!(b.preset, Preset::Bare);
        assert!(!b.shares_coreland());
        assert_eq!(b.backend(), "bare");
        b.validate().unwrap();

        let c = ZoneConfig::core("zone-core");
        assert!(c.shares_coreland());
        assert_eq!(c.backend(), "core");
        assert!(c.shared.contains(&"vfsd".to_string()));
        c.validate().unwrap();

        let s = ZoneConfig::service("zone-linux", "linux");
        assert_eq!(s.backend(), "service");
        assert_eq!(s.services[0].name, "unixulator");
        s.validate().unwrap();
        let w = ZoneConfig::service("zone-win", "windows");
        assert_eq!(w.services[0].name, "windulator");
        w.validate().unwrap();
        let d = ZoneConfig::service("zone-darwin", "darwin");
        assert_eq!(d.services[0].name, "darwulator");

        let v = ZoneConfig::vm("zone-vm", 4);
        assert_eq!(v.backend(), "vm");
        assert_eq!(v.vm.as_ref().unwrap().guest_pages, 4);
        v.validate().unwrap();
    }

    #[test]
    fn partial_sharing_is_a_plain_list() {
        // A zone that shares only netd + displayd (partial coreland).
        let z = ZoneConfig::core("partial").share(&["netd", "displayd"]).with_head(2);
        assert!(z.shares_coreland());
        assert_eq!(z.shared, vec!["netd".to_string(), "displayd".to_string()]);
        assert_eq!(z.backend(), "core");
        z.validate().unwrap();
        // A bare zone with its own services only.
        let b = ZoneConfig::bare("own").with_service(ZoneService::new("myd").argv(&["--x"]));
        assert_eq!(b.backend(), "bare");
        b.validate().unwrap();
    }

    #[test]
    fn validation_rejects_bad_configs() {
        assert!(ZoneConfig::bare("").validate().is_err());
        assert!(ZoneConfig::bare("bad name").validate().is_err());
        assert!(ZoneConfig::bare("x").share(&["vfsd"]).validate().is_err());
        assert!(ZoneConfig::bare("x").share(&["nope"]).validate().is_err());
        // service preset without an ABI server
        let mut s = ZoneConfig::core("s"); s.preset = Preset::Service;
        assert!(s.validate().is_err());
        // vm preset without vm config / out of range pages
        let mut v = ZoneConfig::core("v"); v.preset = Preset::Vm;
        assert!(v.validate().is_err());
        let mut v2 = ZoneConfig::vm("v2", 1); v2.vm.as_mut().unwrap().guest_pages = 61;
        assert!(v2.validate().is_err());
        // display ranges
        assert!(ZoneConfig::core("d").with_head(4).validate().is_err());
        assert!(ZoneConfig::core("d").with_dedicated_display(0).validate().is_err());
        assert!(ZoneConfig::core("d").with_dedicated_display(4).validate().is_ok());
        // dma rid 0
        assert!(ZoneConfig::core("m").with_dma(0).validate().is_err());
    }

    #[test]
    fn json_roundtrip() {
        let z = ZoneConfig::vm("z1", 3).with_quota(2).with_dma(0x18).with_head(1);
        let j = z.to_json();
        let back = ZoneConfig::from_json(&j).unwrap();
        assert_eq!(z, back);
    }

    #[test]
    fn plan_ops_order() {
        let cfg = ZoneConfig::vm("z", 2).with_quota(4).with_dma(0x18)
            .with_service(ZoneService::new("my-svc"));
        let plan = ZonePlan::new(1, cfg).unwrap();
        let ops = plan.create_ops();
        // SET_QUOTA, SPAWN my-svc, BIND_DOMAIN, ZONE_VM_CREATE
        assert_eq!(ops.len(), 4);
        assert_eq!(ops[0].op, op::SET_QUOTA);
        assert_eq!(ops[0].words, vec![1, 4]);
        assert_eq!(ops[1].op, op::SPAWN);
        assert_eq!(ops[1].words[0], 1);
        assert_eq!(ops[1].words[1], name_hash(b"my-svc") as u64);
        assert_eq!(ops[2].op, op::BIND_DOMAIN);
        assert_eq!(ops[2].words, vec![1, 0x18]);
        assert_eq!(ops[3].op, op::ZONE_VM_CREATE);
        assert_eq!(ops[3].words, vec![1, 2]);
        assert_eq!(plan.destroy_ops()[0].op, op::DESTROY_ZONE);
        assert_eq!(plan.vm_run_ops()[0].op, op::ZONE_VM_RUN);
        assert!(ZonePlan::new(9, ZoneConfig::core("x")).is_err());
    }

    #[test]
    fn display_plan_allocates_heads() {
        let mut p = DisplayPlan::new(2);
        assert_eq!(p.allocate(0), Some(0));
        assert_eq!(p.allocate(1), Some(1));
        assert_eq!(p.allocate(2), None);
        assert_eq!(p.head_of(1), Some(1));
        assert_eq!(p.head_of(9), None);
        let mut p4 = DisplayPlan::new(9); // clamped to 4
        assert_eq!(p4.heads, 4);
    }

    #[test]
    fn abi_server_names() {
        assert_eq!(abi_server("linux"), "unixulator");
        assert_eq!(abi_server("darwin"), "darwulator");
        assert_eq!(abi_server("windows"), "windulator");
        assert_eq!(abi_server("android"), "andrulator");
        assert_eq!(abi_server("other"), "unixulator");
    }
}
