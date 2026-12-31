# Example zone plan for easyos (easy-os-zone).
#
# Four presets are just defaults; every field can be overridden, so a zone
# may share all, part, or none of coreland.
{
  display_heads = 4, # one shared displayd with 4 scanout heads (1..=4)
  zones = [
    # bare: only kernel mechanisms; the zone brings its own services.
    {
      name = "bare-1",
      preset = "bare",
      services = [ { name = "myd", argv = ["--port", "9000"], persist = true } ],
    },
    # core: shares the default coreland services; head 1 of the shared displayd.
    {
      name = "core-1",
      preset = "core",
      display = { kind = "head", head = 1 },
      quota = 2,
    },
    # partial sharing: only netd + displayd, head 2 (explicit list replaces defaults).
    {
      name = "partial-1",
      preset = "core",
      shared = [ "netd", "displayd" ],
      display = { kind = "head", head = 2 },
    },
    # service preset (container): core + unixulator (linux ABI translation).
    {
      name = "linux-1",
      preset = "service",
      services = [ { name = "unixulator", argv = ["--root", "/"], persist = true } ],
      display = { kind = "head", head = 3 },
    },
    # vm preset: core + vmmd guest (4 guest pages), DMA domain bound to the zone.
    {
      name = "vm-1",
      preset = "vm",
      vm = { guest_pages = 4, entry_rip = 0 },
      quota = 1,
      dma_rids = [ 24 ],
    },
  ],
}
