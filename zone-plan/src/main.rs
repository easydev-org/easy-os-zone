//! zone-plan — evaluate a Nickel zone file into a validated `easy_zone`
//! plan and print it (JSON) or the `zoned` op sequence.
//!
//! Usage:
//!   zone-plan plan.ncl                 # JSON: {zones:[ZoneConfig...], display:{...}}
//!   zone-plan --ops plan.ncl           # one line per zoned op: "<zone> <op> <words...>"
//!   zone-plan --zone-env plan.ncl      # ZONE_PLAN=<line format> startup env for zoned
//!   zone-plan --check plan.ncl         # validate only (exit 1 on error)
//!
//! The Nickel file returns `{ zones = [ ... ], display_heads = 4 }` where each
//! zone is a record matching `easy_zone::ZoneConfig` (preset/name/shared/
//! services/display/vm/quota/caps/mem_limit/dma_rids).

use easy_zone::{DisplayAlloc, DisplayPlan, Preset, VmConfig, ZoneConfig, ZonePlan, ZoneService};
use serde::Deserialize;

#[derive(Debug, Deserialize, Default)]
struct ZoneNcl {
    #[serde(default)]
    name: String,
    #[serde(default)]
    preset: String,
    #[serde(default)]
    shared: Vec<String>,
    #[serde(default)]
    services: Vec<ZoneNclSvc>,
    #[serde(default)]
    display: Option<ZoneNclDisplay>,
    #[serde(default)]
    vm: Option<ZoneNclVm>,
    #[serde(default)]
    quota: f64,
    #[serde(default)]
    caps: f64,
    #[serde(default)]
    mem_limit: f64,
    #[serde(default)]
    dma_rids: Vec<f64>,
}

#[derive(Debug, Deserialize, Default)]
struct ZoneNclSvc {
    name: String,
    #[serde(default)]
    argv: Vec<String>,
    #[serde(default)]
    env: Vec<String>,
    #[serde(default)]
    persist: bool,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum ZoneNclDisplay {
    None,
    Head { head: f64 },
    Dedicated { heads: f64 },
}

#[derive(Debug, Deserialize, Default)]
struct ZoneNclVm {
    #[serde(default = "default_pages")]
    guest_pages: f64,
    #[serde(default)]
    entry_rip: f64,
}
fn default_pages() -> f64 { 1.0 }

#[derive(Debug, Deserialize, Default)]
struct PlanNcl {
    #[serde(default)]
    zones: Vec<ZoneNcl>,
    #[serde(default = "default_heads")]
    display_heads: f64,
}
fn default_heads() -> f64 { 1.0 }

fn to_config(z: ZoneNcl) -> Result<ZoneConfig, String> {
    let preset = Preset::parse(&z.preset)
        .ok_or_else(|| format!("zone '{}': unknown preset '{}'", z.name, z.preset))?;
    // Start from the preset's defaults, then override every explicit field.
    let mut c = match preset {
        Preset::Bare => ZoneConfig::bare(&z.name),
        Preset::Core => ZoneConfig::core(&z.name),
        Preset::Service => ZoneConfig::core(&z.name),
        Preset::Vm => ZoneConfig::core(&z.name),
    };
    c.preset = preset;
    // `shared`: explicit list replaces the preset default (may be empty).
    if !z.shared.is_empty() { c.shared = z.shared; }
    for s in z.services {
        c.services.push(ZoneService { name: s.name, argv: s.argv, env: s.env, persist: s.persist });
    }
    if let Some(d) = z.display {
        c.display = match d {
            ZoneNclDisplay::None => DisplayAlloc::None,
            ZoneNclDisplay::Head { head } => DisplayAlloc::Head { head: head as u8 },
            ZoneNclDisplay::Dedicated { heads } => DisplayAlloc::Dedicated { heads: heads as u8 },
        };
    }
    if let Some(v) = z.vm {
        c.vm = Some(VmConfig { guest_pages: v.guest_pages as u16, entry_rip: v.entry_rip as u64 });
    }
    c.quota = z.quota as u32;
    c.caps = z.caps as u64;
    c.mem_limit = z.mem_limit as u32;
    c.dma_rids = z.dma_rids.iter().map(|&r| r as u16).collect();
    Ok(c)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("usage: zone-plan [--ops|--check] PLAN.ncl");
        std::process::exit(2);
    }
    let mut want_ops = false;
    let mut check_only = false;
    let mut zone_env = false;
    let mut path = None;
    for a in &args {
        match a.as_str() {
            "--ops" => want_ops = true,
            "--check" => check_only = true,
            "--zone-env" => zone_env = true,
            p => path = Some(p.to_string()),
        }
    }
    let path = match path { Some(p) => p, None => { eprintln!("zone-plan: missing PLAN.ncl"); std::process::exit(2); } };
    let plan: PlanNcl = match nickel_lang_core::deserialize::from_path::<PlanNcl>(&path) {
        Ok(p) => p,
        Err(e) => { eprintln!("zone-plan: nickel error: {:?}", e); std::process::exit(1); }
    };
    if plan.zones.is_empty() { eprintln!("zone-plan: no zones declared"); std::process::exit(1); }
    // Validate every zone and build the plan; allocate display heads for
    // zones that ask for a shared head (Head{head} keeps its explicit head).
    let mut display = DisplayPlan::new(plan.display_heads as u8);
    let mut out_zones = Vec::new();
    let mut plans = Vec::new();
    for (i, zn) in plan.zones.into_iter().enumerate() {
        let mut cfg = match to_config(zn) {
            Ok(c) => c,
            Err(e) => { eprintln!("zone-plan: {}", e); std::process::exit(1); }
        };
        if let DisplayAlloc::Head { head: 255 } = cfg.display {
            // "next free head" sentinel: allocate from the shared displayd.
            match display.allocate(i as u8) {
                Some(h) => cfg.display = DisplayAlloc::Head { head: h },
                None => { eprintln!("zone-plan: no free display head for zone '{}'", cfg.name); std::process::exit(1); }
            }
        } else if let DisplayAlloc::Head { head } = cfg.display {
            // Explicit head: reserve it (reject duplicates).
            if display.assigned.iter().any(|&(_, h)| h == head) {
                eprintln!("zone-plan: display head {} assigned twice", head);
                std::process::exit(1);
            }
            display.assigned.push((i as u8, head));
        }
        match ZonePlan::new(i as u8, cfg) {
            Ok(p) => { out_zones.push(p.cfg.clone()); plans.push(p); }
            Err(e) => { eprintln!("zone-plan: zone {}: {}", i, e); std::process::exit(1); }
        }
    }
    if check_only {
        println!("zone-plan: OK ({} zones, {} display heads)", plans.len(), display.heads);
        return;
    }
    if want_ops {
        for p in &plans {
            for op in p.create_ops() {
                print!("{} {}", p.zone_id, op.op);
                for w in &op.words { print!(" {}", w); }
                println!();
            }
            for op in p.vm_run_ops() {
                print!("{} {} (run)", p.zone_id, op.op);
                for w in &op.words { print!(" {}", w); }
                println!();
            }
            for op in p.destroy_ops() {
                print!("{} {} (destroy)", p.zone_id, op.op);
                for w in &op.words { print!(" {}", w); }
                println!();
            }
        }
        return;
    }
    if zone_env {
        // `ZONE_PLAN=<line format>`: a startup env entry for `zoned` (init
        // passes manifest env through to the service). One record per zone,
        // `|`-separated, fields `k=v` `;`-separated:
        //   zone=<name>;preset=<p>;quota=<n>;services=<a,b>;dma=<rid,rid>;vm=<pages>
        // (the no_std zoned parses this without a JSON dependency).
        let mut recs: Vec<String> = Vec::new();
        for (i, z) in out_zones.iter().enumerate() {
            let svcs: Vec<String> = z.services.iter().map(|s| s.name.clone()).collect();
            let dma: Vec<String> = z.dma_rids.iter().map(|r| r.to_string()).collect();
            let vm = z.vm.as_ref().map(|v| v.guest_pages).unwrap_or(0);
            recs.push(format!(
                "idx={};zone={};preset={};quota={};services={};dma={};vm={}",
                i, z.name, z.preset.as_str(), z.quota, svcs.join(","), dma.join(","), vm));
        }
        println!("ZONE_PLAN={}", recs.join("|"));
        return;
    }
    let j = serde_json::to_string(&out_zones).unwrap_or_default();
    println!("{{\"zones\":{},\"display_heads\":{}}}", j, display.heads);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zone_env_line_format() {
        // Same format `zoned` parses (no_std, no JSON): one record per zone,
        // `|`-separated, `k=v` `;`-separated.
        let z = ZoneConfig::vm("vm-1", 4).with_quota(1).with_dma(24);
        let svcs: Vec<String> = z.services.iter().map(|s| s.name.clone()).collect();
        let dma: Vec<String> = z.dma_rids.iter().map(|r| r.to_string()).collect();
        let line = format!("idx=3;zone={};preset={};quota={};services={};dma={};vm={}",
            z.name, z.preset.as_str(), z.quota, svcs.join(","), dma.join(","),
            z.vm.as_ref().map(|v| v.guest_pages).unwrap_or(0));
        assert_eq!(line, "idx=3;zone=vm-1;preset=vm;quota=1;services=;dma=24;vm=4");
        assert!(line.len() < 120);
    }

    #[test]
    fn nickel_plan_evaluates_to_configs() {
        let ncl = r#"
{
  zones = [
    { name = "bare-1", preset = "bare", services = [ { name = "myd", argv = ["--x"] } ] },
    { name = "core-1", preset = "core", shared = ["netd", "displayd"], display = { kind = "head", head = 1 } },
    { name = "linux-1", preset = "service", services = [ { name = "unixulator", persist = true } ] },
    { name = "vm-1", preset = "vm", vm = { guest_pages = 4 }, quota = 2, dma_rids = [24] },
  ],
  display_heads = 4,
}
"#;
        let p: PlanNcl = nickel_lang_core::deserialize::from_str::<PlanNcl>(ncl).unwrap();
        assert_eq!(p.zones.len(), 4);
        assert_eq!(p.display_heads, 4.0);
        let cfgs: Vec<ZoneConfig> = p.zones.into_iter().map(|z| to_config(z).unwrap()).collect();
        assert_eq!(cfgs[0].preset, Preset::Bare);
        assert_eq!(cfgs[0].backend(), "bare");
        assert_eq!(cfgs[1].shared, vec!["netd".to_string(), "displayd".to_string()]);
        assert_eq!(cfgs[1].backend(), "core");
        assert_eq!(cfgs[2].backend(), "service");
        assert_eq!(cfgs[2].services[0].name, "unixulator");
        assert_eq!(cfgs[3].backend(), "vm");
        assert_eq!(cfgs[3].vm.as_ref().unwrap().guest_pages, 4);
        assert_eq!(cfgs[3].quota, 2);
        assert_eq!(cfgs[3].dma_rids, vec![24]);
        for (i, c) in cfgs.into_iter().enumerate() { ZonePlan::new(i as u8, c).unwrap(); }
    }
}
