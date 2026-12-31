# A zone that shares only displayd (dedicated 2-head instance) + netd, and a
# bare zone with a private displayd of its own.
{
  display_heads = 1,
  zones = [
    {
      name = "shared-net",
      preset = "core",
      shared = [ "netd", "displayd" ],
      display = { kind = "dedicated", heads = 2 },
    },
    {
      name = "own-display",
      preset = "bare",
      display = { kind = "dedicated", heads = 1 },
      services = [ { name = "displayd", persist = true } ],
    },
  ],
}
