# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/zfs-vm.nix
#
# NixOS VM tests of the converge service against REAL pools (a file-sized disk per VM, a pool
# created the way an installer would). Heavy (three VMs, ZFS), so they are a package, not part of
# the fast eval checks:
#
#   nix build .#zfs-vm-tests            (needs the kvm system feature; works, slowly, without)
#
# What is proven, each against a real `zfs`:
#   machine  (report mode)  creation, creation-time properties, parents, volume, airbag, untouched
#                           strays, manual datasets, drift reported and NOT fixed, idempotence
#   applier  (apply mode)   only the allow-list is repaired, verified; unsafe and creation-time
#                           drift is left alone even in apply mode
#   refuser                 a pool that is not there is refused, the others still converge, the unit fails
{
  pkgs,
  lib,
  zfsModule,
}:

let
  fixture = import ./zfs-fixtures.nix { reserve = "100M"; };
  # A second pool that the VMs never have: the refusal case.
  ghost = {
    datasets = {
      "ghost" = {
        properties = {
          casesensitivity = "mixed";
          normalization = "formC";
          utf8only = "on";
          acltype = "nfsv4";
        };
      };
      "ghost/x" = { };
    };
  };

  base =
    { ... }:
    {
      imports = [ zfsModule ];
      networking.hostId = "8425e349";
      boot.supportedFilesystems = [ "zfs" ];
      boot.zfs.forceImportRoot = false;
      virtualisation.emptyDiskImages = [ 512 ];
      virtualisation.memorySize = 1536;
      nixfs.zfs = {
        enable = true;
        catalogs = [ fixture ];
        interval = null;
      };
    };

  demandAll = [
    "tank/data/app1"
    "tank/data/app2/sub"
    "tank/sys/root"
    "tank/sys/nix"
    "tank/vols/v1"
    "tank/reserve"
    "tank/replica"
  ];

  # The pool as an installer would leave it: only the root dataset, with the catalog's -O set.
  mkPool = ''
    zpool create -f -o ashift=12 \
      -O casesensitivity=mixed -O normalization=formC -O utf8only=on -O acltype=nfsv4 \
      -O recordsize=1M -O compression=zstd -O atime=off -O xattr=sa -O mountpoint=/tank \
      tank /dev/vdb
  '';

  helpers = ''
    import json

    def status(m):
        return json.loads(m.succeed("cat /var/lib/nixfs-zfs/status.json"))

    def prop(m, ds, p):
        return m.succeed(f"zfs get -H -o value {p} {ds}").strip()

    def src(m, ds, p):
        return m.succeed(f"zfs get -H -o source {p} {ds}").strip()

    def drift(st, ds, p):
        hits = [d for d in st["drift"] if d["dataset"] == ds and d["property"] == p]
        return hits[0] if hits else None

    def exists(m, ds):
        return m.succeed(f"zfs list -H -o name -t all {ds} 2>/dev/null || true").strip() == ds
  '';
in
pkgs.testers.runNixOSTest {
  name = "nixfs-zfs";

  nodes = {
    machine = {
      imports = [ base ];
      # The periodic run too: its timer must not close an ordering cycle with the early service.
      nixfs.zfs.interval = lib.mkForce "daily";
      nixfs.zfs.demand = demandAll;
    };
    applier = {
      imports = [ base ];
      # Not ordered before the mount pass: the service mounts what it creates, itself.
      nixfs.zfs.beforeMount = false;
      nixfs.zfs.mode = "apply";
      nixfs.zfs.demand = demandAll;
    };
    refuser = {
      imports = [ base ];
      nixfs.zfs.catalogs = [ ghost ];
      nixfs.zfs.demand = [
        "tank/data/app1"
        "ghost/x"
      ];
    };
  };

  testScript = ''
    ${helpers}
    start_all()
    for m in (machine, applier, refuser):
        m.wait_for_unit("multi-user.target")
        # An ordering cycle makes systemd delete other jobs at boot: the service must not cause one.
        cyc = m.succeed("journalctl -b _PID=1 --no-pager -o cat | grep -i -e 'ordering cycle' -e 'deleted to break' || true")
        assert cyc.strip() == "", cyc

    # ── 0. a pool that is not there: refused at boot, nothing invented ──────────────────────
    st = status(machine)
    assert st["result"] == "refused", st["result"]
    assert st["counts"]["created"] == 0
    assert any("tank" in r["scope"] for r in st["refusals"]), st["refusals"]

    # ── 1. create-only, creation-time properties right ─────────────────────────────────────
    machine.succeed("""${mkPool}""")
    # A stray the catalog does not know, and a parent that disagrees with the catalog on a
    # creation-time property: the child must still get the catalog's value, explicitly.
    machine.succeed("zfs create -o casesensitivity=sensitive tank/stray")
    machine.succeed("zfs create -o normalization=none -o recordsize=128K tank/data")
    machine.succeed("systemctl start nixfs-zfs-converge.service")
    st = status(machine)
    print(st["counts"])
    assert st["result"] == "drift", st["result"]          # the wrong tank/data, the manual replica
    assert st["mode"] == "report"

    for ds in ["tank/data/app1", "tank/data/app2", "tank/data/app2/sub", "tank/sys", "tank/sys/root",
               "tank/sys/nix", "tank/vols", "tank/vols/v1", "tank/reserve"]:
        assert exists(machine, ds), f"{ds} was not created"

    # The byte-exact tree got its own creation-time properties, not the root's.
    assert prop(machine, "tank/sys/nix", "casesensitivity") == "sensitive"
    assert prop(machine, "tank/sys/nix", "normalization") == "none"
    assert prop(machine, "tank/sys/nix", "utf8only") == "off"
    assert prop(machine, "tank/sys/nix", "acltype") == "posix"
    # The content tree: formC although the live parent tank/data says none.
    assert prop(machine, "tank/data/app1", "normalization") == "formC", prop(machine, "tank/data/app1", "normalization")
    assert prop(machine, "tank/data/app1", "casesensitivity") == "mixed"
    assert prop(machine, "tank/data/app1", "utf8only") == "on"
    # A child states only what differs: it inherits the recordsize and says so.
    assert prop(machine, "tank/data/app1", "recordsize") == "128K"
    assert src(machine, "tank/data/app1", "recordsize").startswith("inherited"), src(machine, "tank/data/app1", "recordsize")
    assert prop(machine, "tank/data/app2/sub", "compression") == "lz4"
    assert src(machine, "tank/data/app2/sub", "compression").startswith("inherited")
    # Mount properties as the catalog says.
    assert prop(machine, "tank/sys/root", "mountpoint") == "/"
    assert prop(machine, "tank/sys/root", "canmount") == "noauto"
    assert prop(machine, "tank/sys/nix", "mountpoint") == "legacy"
    assert not machine.succeed("mount | grep ' on / type zfs' || true").strip(), "the root dataset must never be mounted by the service"

    # The parents of a demanded child were created from the catalog.
    assert prop(machine, "tank/data/app2", "recordsize") == "16K"
    created = [c["name"] for c in st["created"]]
    assert created.index("tank/data/app2") < created.index("tank/data/app2/sub"), created

    # A volume with its creation-time block size.
    assert prop(machine, "tank/vols/v1", "volblocksize") == "16K"
    assert prop(machine, "tank/vols/v1", "volsize") == "8M"

    # create=manual is never created; the stray is untouched and reported.
    assert not exists(machine, "tank/replica")
    assert any(m["name"] == "tank/replica" for m in st["missing"]), st["missing"]
    assert exists(machine, "tank/stray")
    assert "tank/stray" in st["unexpected"], st["unexpected"]

    # The wrong creation-time property of the live parent is reported, never repaired.
    d = drift(st, "tank/data", "normalization")
    assert d and d["class"] == "immutable" and d["action"] == "none", d
    assert prop(machine, "tank/data", "normalization") == "none"

    # ── 2. the airbag reserve ──────────────────────────────────────────────────────────────
    assert prop(machine, "tank/reserve", "refreservation") == "100M"
    assert prop(machine, "tank/reserve", "mountpoint") == "none"
    free = int(machine.succeed("zpool list -Hp -o free tank").strip())
    avail = int(machine.succeed("zfs get -Hp -o value available tank/data/app1").strip())
    assert free - avail >= 90 * 1024 * 1024, (free, avail)      # the reserve is held back from every dataset
    machine.succeed("zfs mount tank/data/app1")
    # Fill the pool: writes stop while the pool still has the reserve physically free.
    machine.execute("dd if=/dev/urandom of=/tank/data/app1/fill bs=1M count=600 2>/dev/null")
    machine.succeed("sync")
    free_full = int(machine.succeed("zpool list -Hp -o free tank").strip())
    assert free_full >= 60 * 1024 * 1024, free_full
    machine.succeed("rm /tank/data/app1/fill")          # deleting works while full
    machine.succeed("sync")
    machine.succeed("zfs unmount tank/data/app1")

    # ── 3. drift is reported, not fixed ────────────────────────────────────────────────────
    machine.succeed("zfs set recordsize=4K tank/data/app2")
    machine.succeed("zfs set compression=zle tank/sys/nix")
    machine.succeed("zfs set mountpoint=/oops tank/data/app1")
    machine.succeed("systemctl start nixfs-zfs-converge.service")      # drift does not fail the unit
    st = status(machine)
    for ds, p, cls in [("tank/data/app2", "recordsize", "mutable"), ("tank/sys/nix", "compression", "mutable"),
                       ("tank/data/app1", "mountpoint", "manual")]:
        d = drift(st, ds, p)
        assert d and d["class"] == cls and d["root"], (ds, p, d)
    assert prop(machine, "tank/data/app2", "recordsize") == "4K"
    assert prop(machine, "tank/sys/nix", "compression") == "zle"
    assert prop(machine, "tank/data/app1", "mountpoint") == "/oops"
    assert st["counts"]["applied"] == 0 and st["applied"] == []
    assert st["counts"]["created"] == 0, "a second run must create nothing"
    assert machine.succeed("systemctl is-failed nixfs-zfs-converge.service || true").strip() != "failed"

    # ── 4. apply mode: only the allow-list, verified ───────────────────────────────────────
    applier.succeed("""${mkPool}""")
    applier.succeed("zfs create -o normalization=none -o recordsize=128K tank/data")    # wrong at creation, stays wrong
    applier.succeed("systemctl start nixfs-zfs-converge.service")
    assert exists(applier, "tank/data/app2/sub")
    # beforeMount=false: the service mounted exactly the filesystems it created whose mountpoint is
    # an ordinary path; the property-mounted root and the legacy mount are left alone.
    applier.succeed("findmnt /tank/data/app1")
    applier.succeed("findmnt /tank/sys")
    applier.fail("findmnt /tank/sys/root")
    applier.fail("findmnt /tank/data/app1/nope")
    cre = {c["name"]: c for c in status(applier)["created"]}
    assert cre["tank/data/app1"]["mounted"] is True and cre["tank/sys/root"]["mounted"] is None, cre
    applier.succeed("zfs set recordsize=4K tank/data/app2")        # declared by the catalog: set back
    applier.succeed("zfs set recordsize=8K tank/data/app1")        # catalog inherits: inherit
    applier.succeed("zfs set mountpoint=/oops tank/sys/nix")       # unsafe: never applied
    applier.succeed("systemctl start nixfs-zfs-converge.service")
    st = status(applier)
    assert st["mode"] == "apply"
    assert prop(applier, "tank/data/app2", "recordsize") == "16K"
    assert prop(applier, "tank/data/app1", "recordsize") == "128K"
    assert src(applier, "tank/data/app1", "recordsize").startswith("inherited")
    assert prop(applier, "tank/sys/nix", "mountpoint") == "/oops"
    assert prop(applier, "tank/data", "normalization") == "none"   # creation-time: untouched even in apply mode
    done = {(a["dataset"], a["property"]): a for a in st["applied"]}
    assert done[("tank/data/app2", "recordsize")]["action"] == "set" and done[("tank/data/app2", "recordsize")]["verified"]
    assert done[("tank/data/app1", "recordsize")]["action"] == "inherit" and done[("tank/data/app1", "recordsize")]["verified"]
    assert ("tank/sys/nix", "mountpoint") not in done and ("tank/data", "normalization") not in done
    left = {(d["dataset"], d["property"]): d for d in st["drift"] if d["root"]}
    assert left[("tank/sys/nix", "mountpoint")]["class"] == "manual"
    assert left[("tank/data", "normalization")]["class"] == "immutable"
    assert not any(k[1] in ("recordsize",) for k in left), left

    # ── 5. one pool refused, the other still converges, the unit fails ─────────────────────
    refuser.succeed("""${mkPool}""")
    refuser.fail("systemctl start nixfs-zfs-converge.service")
    st = status(refuser)
    assert st["result"] == "refused", st["result"]
    assert exists(refuser, "tank/data/app1"), "the healthy pool is converged although another is refused"
    assert any(r["scope"] == "ghost" for r in st["refusals"]), st["refusals"]
    assert st["pools"]["ghost"]["result"] == "refused" and st["pools"]["tank"]["result"] in ("ok", "drift")
    assert not exists(refuser, "ghost"), "nothing is invented for a missing pool"
  '';
}
