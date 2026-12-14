# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/zfs.nix
#
# EVAL-TIME tests of the declarative ZFS dataset plane: ../lib/zfs.nix on its own, then
# ../modules/zfs.nix evaluated through NixOS's own eval-config. Nothing here touches a pool; the
# claims under test are about what is accepted, what is refused at build time, and what is rendered
# for the converge tool. The tool and the pool behaviour are tested by `cargo test` and the VM tests.
{
  lib,
  pkgs,
  nixpkgs,
  system,
  check,
  nixosModule,
}:

let
  z = import ../lib/zfs.nix { inherit lib; };
  fixture = import ./zfs-fixtures.nix { };
  catalog = fixture.datasets;

  failed = e: !(builtins.tryEval (builtins.deepSeq e true)).success;
  has = needle: list: lib.any (e: lib.hasInfix needle e) list;
  names = lib.sort (a: b: a < b);

  eff = z.resolve catalog;
  man = z.manifest {
    inherit catalog;
    demand = [
      "tank/data/app2/sub"
      "tank/sys/root"
    ];
    install = [ "tank/sys/nix" ];
  };
  byName = n: lib.findFirst (d: d.name == n) null man.datasets;

  # ── the module, through NixOS's eval-config ──────────────────────────────────────────────
  evalZfs =
    extra:
    (import (nixpkgs + "/nixos/lib/eval-config.nix") {
      inherit system;
      modules = [
        nixosModule
        {
          nixfs.zfs = {
            enable = true;
            catalogs = [ fixture ];
          };
          boot.supportedFilesystems = [ "zfs" ];
          boot.zfs.forceImportRoot = false;
          networking.hostId = "8425e349";
          boot.loader.grub.enable = false;
          fileSystems."/" = {
            device = "none";
            fsType = "tmpfs";
          };
          system.stateVersion = "25.05";
        }
        extra
      ];
    }).config;
  buildFails =
    extra: !(builtins.tryEval (builtins.seq (evalZfs extra).system.build.toplevel true)).success;

  good = evalZfs {
    nixfs.zfs.demand = [
      "tank/data/app1"
      "tank/vols/v1"
    ];
    nixfs.zfs.install = {
      "tank/sys/root".mountpoint = "/";
      "tank/sys/nix".mountpoint = "/nix";
    };
  };
  svc = good.systemd.services.nixfs-zfs-converge;
  manifestJson = builtins.fromJSON (builtins.readFile good.nixfs.zfs.manifestFile);
in
[
  # ── policy ──
  (check "zfs: the shared policy names the creation-time properties" (lib.all
    (p: builtins.elem p z.policy.creationOnly)
    [
      "casesensitivity"
      "normalization"
      "utf8only"
      "encryption"
      "volblocksize"
    ]
  ) "creationOnly = ${toString z.policy.creationOnly}")

  # ── resolution ──
  (check "zfs: a child inherits from its parent and states only what differs"
    (
      eff."tank/data/app1".recordsize == "128K"
      && eff."tank/data/app2/sub".recordsize == "16K"
      && eff."tank/data/app2/sub".compression == "lz4"
      && eff."tank/data/app1".compression == "zstd"
    )
    "app1 recordsize=${eff."tank/data/app1".recordsize}, sub compression=${
      eff."tank/data/app2/sub".compression
    }"
  )
  (check "zfs: creation-time properties inherit down a tree and change where the tree says so" (
    eff."tank/data/app1".casesensitivity == "mixed"
    && eff."tank/sys/nix".casesensitivity == "sensitive"
    && eff."tank/sys/nix".utf8only == "off"
    && eff."tank/sys/nix".acltype == "posixacl"
  ) "data=${eff."tank/data/app1".casesensitivity}, sys=${eff."tank/sys/nix".casesensitivity}")
  (check "zfs: properties ZFS does not inherit are not carried down (canmount, reservations)" (
    !(eff."tank/sys/root" ? refreservation)
    && !(eff."tank/reserve" ? canmount)
    && eff."tank/reserve".refreservation == "10M"
  ) "root canmount=${eff."tank/sys/root".canmount}")
  (check "zfs: the mountpoint is derived like ZFS derives it" (
    eff."tank".mountpoint == "/tank"
    && eff."tank/data/app2/sub".mountpoint == "/tank/data/app2/sub"
    && eff."tank/sys/root".mountpoint == "/"
    && eff."tank/sys/nix".mountpoint == "legacy"
  ) "root=${eff."tank/sys/root".mountpoint}, nix=${eff."tank/sys/nix".mountpoint}")
  (check "zfs: below a property-mounted root the derived mountpoint starts at /" (
    (z.resolve {
      "p" = {
        properties = {
          mountpoint = "/";
        };
      };
      "p/x" = { };
      "p/legacy" = {
        properties.mountpoint = "legacy";
      };
      "p/legacy/y" = { };
    })."p/x".mountpoint == "/x"
    &&
      (z.resolve {
        "p" = {
          properties = {
            mountpoint = "legacy";
          };
        };
        "p/x" = { };
      })."p/x".mountpoint == "legacy"
  ) "derivation from / and from legacy")
  (check "zfs: a volume takes the properties that apply to a volume and no mountpoint or ACL" (
    eff."tank/vols/v1".compression == "lz4"
    && !(eff."tank/vols/v1" ? mountpoint)
    && !(eff."tank/vols/v1" ? acltype)
    && !(eff."tank/vols/v1" ? casesensitivity)
    && eff."tank/vols/v1".volblocksize == "16K"
  ) "volume keys: ${toString (builtins.attrNames eff."tank/vols/v1")}")

  # ── closure ──
  (check
    "zfs: the closure is demand plus install plus every ancestor, parent first, without duplicates"
    (
      z.closureOf {
        demand = [ "tank/data/app2/sub" ];
        install = [ "tank/sys/nix" ];
      } == [
        "tank"
        "tank/data"
        "tank/data/app2"
        "tank/data/app2/sub"
        "tank/sys"
        "tank/sys/nix"
      ]
    )
    "closure of app2/sub + sys/nix"
  )
  (check "zfs: a demanded child under a missing parent pulls the parents in" (
    z.chainOf "tank/a/b/c" == [
      "tank"
      "tank/a"
      "tank/a/b"
      "tank/a/b/c"
    ]
  ) "chain")

  # ── checks that must pass ──
  (check "zfs: a valid demand has no errors"
    (
      z.check {
        inherit catalog;
        demand = builtins.attrNames catalog;
      } == [ ]
    )
    (
      toString (
        z.check {
          inherit catalog;
          demand = builtins.attrNames catalog;
        }
      )
    )
  )

  # ── checks that must fail ──
  (check "zfs: a demand that is not in the catalog is refused, by name" (has "tank/data/typo" (
    z.check {
      inherit catalog;
      demand = [ "tank/data/typo" ];
    }
  )) "unknown demand")
  (check "zfs: a catalog entry whose parent is missing is refused" (has "no parent" (
    z.catalogErrors { "p/a/b" = { }; }
  )) "orphan")
  (check "zfs: creation-time properties must be fully specified after inheritance" (has "utf8only" (
    z.check {
      catalog = {
        "p" = {
          properties = {
            casesensitivity = "mixed";
            normalization = "formC";
            acltype = "nfsv4";
          };
        };
        "p/a" = { };
      };
      demand = [ "p/a" ];
    }
  )) "no utf8only")
  (check "zfs: an incomplete entry that nobody demands does not fail the build" (
    z.check {
      catalog = {
        "p" = { };
      };
      demand = [ ];
    } == [ ]
  ) "undemanded incomplete root")
  (check "zfs: a volume needs a size and a block size" (has "volsize" (
    z.check {
      catalog = {
        "p" = {
          properties = {
            casesensitivity = "mixed";
            normalization = "formC";
            utf8only = "on";
            acltype = "nfsv4";
          };
        };
        "p/v" = {
          type = "volume";
          properties.volblocksize = "16K";
        };
      };
      demand = [ "p/v" ];
    }
  )) "volume without volsize")
  (check "zfs: quotas are refused, 'none' is allowed" (
    has "no quotas" (
      z.catalogErrors {
        "p" = {
          properties.quota = "10G";
        };
      }
    )
    && has "no quotas" (
      z.catalogErrors {
        "p" = {
          properties.refquota = "1G";
        };
      }
    )
    &&
      z.catalogErrors {
        "p" = {
          properties.quota = "none";
        };
      } == [ ]
  ) "quota rules")
  (check "zfs: a reservation is allowed only on the airbag, and the airbag must not mount" (
    has "not an airbag" (
      z.catalogErrors {
        "p" = {
          properties.refreservation = "10G";
        };
      }
    )
    && has "must not mount" (
      z.catalogErrors {
        "p" = {
          airbag = true;
          properties.refreservation = "10G";
        };
      }
    )
    &&
      z.catalogErrors {
        "p" = {
          airbag = true;
          properties = {
            mountpoint = "none";
            refreservation = "10G";
          };
        };
      } == [ ]
  ) "airbag rules")
  (check "zfs: a guarantee dataset may carry a refreservation floor, never a ceiling, never a plain reservation, and it must mount" (
    z.catalogErrors {
      "p" = {
        guarantee = true;
        properties = {
          mountpoint = "/p";
          refreservation = "5G";
        };
      };
    } == [ ]
    && has "no quotas" (
      z.catalogErrors {
        "p" = {
          guarantee = true;
          properties = {
            mountpoint = "/p";
            quota = "10G";
          };
        };
      }
    )
    && has "no quotas" (
      z.catalogErrors {
        "p" = {
          guarantee = true;
          properties = {
            mountpoint = "/p";
            refquota = "10G";
          };
        };
      }
    )
    && has "not a guarantee dataset" (
      z.catalogErrors {
        "p" = {
          guarantee = true;
          properties = {
            mountpoint = "/p";
            reservation = "5G";
          };
        };
      }
    )
    && has "not a guarantee dataset" (
      z.catalogErrors {
        "p" = {
          properties.refreservation = "5G";
        };
      }
    )
    && has "both airbag and guarantee" (
      z.catalogErrors {
        "p" = {
          airbag = true;
          guarantee = true;
          properties.mountpoint = "none";
        };
      }
    )
    && has "must mount" (
      z.catalogErrors {
        "p" = {
          guarantee = true;
          properties.mountpoint = "none";
        };
      }
    )
    && has "guarantee must be a boolean" (
      z.catalogErrors {
        "p" = {
          guarantee = "yes";
        };
      }
    )
  ) "guarantee rules")
  (check "zfs: a boolean where a string belongs, an unknown enum value and a mistyped key are refused"
    (
      has "non-empty string" (
        z.catalogErrors {
          "p" = {
            properties.atime = false;
          };
        }
      )
      && has "not one of" (
        z.catalogErrors {
          "p" = {
            properties.atime = "yes";
          };
        }
      )
      && has "unknown key" (
        z.catalogErrors {
          "p" = {
            property = { };
          };
        }
      )
      && has "not a valid dataset name" (z.catalogErrors { "p//a" = { }; })
    )
    "type rules"
  )
  (check "zfs: nothing may sit below a volume, and a filesystem has no volsize" (
    has "below the volume" (
      z.catalogErrors {
        "p" = { };
        "p/v" = {
          type = "volume";
        };
        "p/v/x" = { };
      }
    )
    && has "sets volsize" (
      z.catalogErrors {
        "p" = {
          properties.volsize = "1G";
        };
      }
    )
  ) "volume rules")
  (check "zfs: sparse defaults to false, is carried into the manifest, and is refused on a filesystem"
    (
      (z.normalise {
        "p/v" = {
          type = "volume";
        };
      })."p/v".sparse == false
      &&
        (lib.findFirst (d: d.name == "tank/vols/thin") null (
          (z.manifest {
            inherit catalog;
            demand = [ "tank/vols/thin" ];
          }).datasets
        )).sparse == true
      && has "sparse" (
        z.catalogErrors {
          "p" = {
            sparse = true;
          };
        }
      )
    )
    "sparse rules"
  )
  (check "zfs: create=manual and volumes cannot be made at install time" (
    has "create=manual" (
      z.check {
        inherit catalog;
        demand = [ ];
        install = [ "tank/replica" ];
      }
    )
    && has "volume" (
      z.check {
        inherit catalog;
        demand = [ ];
        install = [ "tank/vols/v1" ];
      }
    )
  ) "install rules")
  (check "zfs: one authority: the same dataset in two catalogs is an error, disjoint catalogs merge" (
    failed (
      z.mergeCatalogs [
        { "p" = { }; }
        { "p" = { }; }
      ]
    )
    &&
      builtins.attrNames (
        z.mergeCatalogs [
          { "p" = { }; }
          { "q" = { }; }
        ]
      ) == [
        "p"
        "q"
      ]
  ) "mergeCatalogs")

  # ── manifest ──
  (check "zfs: the manifest lists the closure parent first and marks what was asked for" (
    map (d: d.name) man.datasets == z.closureOf {
      demand = [
        "tank/data/app2/sub"
        "tank/sys/root"
      ];
      install = [ "tank/sys/nix" ];
    }
    && (byName "tank/data/app2/sub").demanded
    && (byName "tank/sys/nix").demanded
    && !(byName "tank/data").demanded
    && !(byName "tank").demanded
  ) "demanded flags")
  (check "zfs: the manifest carries both the entry's own properties and the resolved ones" (
    (byName "tank/data/app2").own == {
      recordsize = "16K";
      compression = "lz4";
    }
    && (byName "tank/data/app2").effective.utf8only == "on"
    && (byName "tank/data").own == { recordsize = "128K"; }
    && (byName "tank/data/app2/sub").own == { }
  ) "own/effective")
  (check "zfs: the manifest names every catalog dataset and the runtime subtrees" (
    man.catalog == names (builtins.attrNames catalog)
    && man.runtime == [ "tank/cache" ]
    && man.pools == [ "tank" ]
  ) "catalog and runtime lists")
  (check "zfs: the manifest id is stable for the same input and changes with the mode" (
    man.id == (z.manifest {
      inherit catalog;
      demand = [
        "tank/data/app2/sub"
        "tank/sys/root"
      ];
      install = [ "tank/sys/nix" ];
    }).id
    &&
      man.id != (z.manifest {
        inherit catalog;
        demand = [
          "tank/data/app2/sub"
          "tank/sys/root"
        ];
        install = [ "tank/sys/nix" ];
        mode = "apply";
      }).id
  ) "id")

  # ── disko ──
  (
    let
      d = z.diskoPool {
        inherit catalog;
        pools = fixture.pools;
        pool = "tank";
        install = {
          "tank/sys/root".mountpoint = "/";
          "tank/sys/nix".mountpoint = "/nix";
        };
      };
    in
    check
      "zfs: the disko rendering has the pool options, the root's -O set and the install datasets with explicit creation-time properties"
      (
        d.type == "zpool"
        && d.options.ashift == "12"
        && d.rootFsOptions.casesensitivity == "mixed"
        && d.rootFsOptions.recordsize == "1M"
        &&
          builtins.attrNames d.datasets == [
            "sys"
            "sys/nix"
            "sys/root"
          ]
        && d.datasets."sys/root".options.casesensitivity == "sensitive"
        && d.datasets."sys/root".options.utf8only == "off"
        && d.datasets."sys/root".options.acltype == "posixacl"
        && d.datasets."sys/root".options.canmount == "noauto"
        && d.datasets."sys/root".mountpoint == "/"
        && d.datasets."sys/nix".mountpoint == "/nix"
        && !(d.datasets.sys ? mountpoint)
      )
      "datasets: ${toString (builtins.attrNames d.datasets)}"
  )

  # ── the module ──
  (check "zfs module: a valid declaration builds, with the service and the daily timer" (
    !buildFails { nixfs.zfs.demand = [ "tank/data/app1" ]; }
    && svc.serviceConfig.Type == "oneshot"
    && good.systemd.timers ? nixfs-zfs-converge
    && good.systemd.timers.nixfs-zfs-converge.timerConfig.OnCalendar == "daily"
    && good.systemd.timers.nixfs-zfs-converge.unitConfig.DefaultDependencies == false
  ) "service + timer")
  (check "zfs module: the service reports by default and orders itself before the mount pass" (
    manifestJson.mode == "report"
    && manifestJson.create
    && lib.elem "zfs-mount.service" svc.before
    && svc.unitConfig.DefaultDependencies == false
    && lib.elem "zfs-import.target" svc.after
    && lib.hasInfix "converge --manifest" svc.serviceConfig.ExecStart
    && lib.hasInfix "--status /var/lib/nixfs-zfs/status.json" svc.serviceConfig.ExecStart
    && !(lib.hasInfix "--mount-created" svc.serviceConfig.ExecStart)
  ) "mode=${manifestJson.mode}")
  (check "zfs module: the manifest the service reads is the closure of demand and install" (
    map (d: d.name) manifestJson.datasets == good.nixfs.zfs.closure
    && lib.elem "tank/data/app1" good.nixfs.zfs.closure
    && lib.elem "tank/sys/root" good.nixfs.zfs.closure
    && !(lib.elem "tank/data/app2" good.nixfs.zfs.closure)
  ) "closure: ${toString good.nixfs.zfs.closure}")
  (check "zfs module: an unknown demand fails the build" (buildFails {
    nixfs.zfs.demand = [ "tank/data/nope" ];
  }) "unknown demand")
  (check "zfs module: an install dataset that is not in the catalog fails the build" (buildFails {
    nixfs.zfs.install."tank/nope".mountpoint = "/";
  }) "unknown install")
  (check "zfs module: apply mode and create=false reach the manifest" (
    let
      c = evalZfs {
        nixfs.zfs = {
          mode = "apply";
          create = false;
          failOnDrift = true;
          interval = null;
          demand = [ "tank/data/app1" ];
        };
      };
      m = builtins.fromJSON (builtins.readFile c.nixfs.zfs.manifestFile);
    in
    m.mode == "apply" && !m.create && m.failOnDrift && !(c.systemd.timers ? nixfs-zfs-converge)
  ) "apply, no create, no timer")
  (check
    "zfs module: without beforeMount the service mounts what it creates and does not order itself before zfs-mount"
    (
      let
        c = evalZfs {
          nixfs.zfs = {
            beforeMount = false;
            after = [ "import-cold.service" ];
            demand = [ "tank/data/app1" ];
          };
        };
        s = c.systemd.services.nixfs-zfs-converge;
      in
      !(lib.elem "zfs-mount.service" s.before)
      && !(s.unitConfig ? DefaultDependencies)
      && lib.elem "import-cold.service" s.after
      && lib.hasInfix "--mount-created" s.serviceConfig.ExecStart
    )
    "beforeMount=false"
  )
  (check "zfs module: the start timeout is 2 min when the unit sits before zfs-mount, 10 min when it does not, and follows an override" (
    let
      before = evalZfs { nixfs.zfs.demand = [ "tank/data/app1" ]; };
      after = evalZfs {
        nixfs.zfs = {
          beforeMount = false;
          demand = [ "tank/data/app1" ];
        };
      };
      custom = evalZfs {
        nixfs.zfs = {
          timeoutStartSec = "5min";
          demand = [ "tank/data/app1" ];
        };
      };
      t = c: c.systemd.services.nixfs-zfs-converge.serviceConfig.TimeoutStartSec;
    in
    t before == "2min" && t after == "10min" && t custom == "5min"
  ) "timeoutStartSec")
  (check "zfs module: the disko rendering is exposed per pool and the module writes no disko option" (
    good.nixfs.zfs.disko.tank.datasets."sys/root".mountpoint == "/" && !(good ? disko)
  ) "disko.tank")
  (check "zfs module: disabled, it adds nothing" (
    let
      c = evalZfs { nixfs.zfs.enable = lib.mkForce false; };
    in
    !(c.systemd.services ? nixfs-zfs-converge) && !(c.systemd.timers ? nixfs-zfs-converge)
  ) "enable=false")
  (check "zfs: node documents reach the manifest, and a wrong one is refused" (
    let
      docs = {
        "tank/data" = {
          purpose = "the data";
          allow = [ "lost-and-found" ];
          content = "layout";
        };
      };
      m = z.manifest {
        inherit catalog docs;
        demand = [ "tank/data" ];
        nodes = {
          check = true;
        };
      };
    in
    m.docs."tank/data".purpose == "the data"
    && m.nodes.check
    && z.checkDocs { inherit catalog docs; } == [ ]
    && has "not a dataset" (z.checkDocs { inherit catalog; docs."tank/none" = { }; })
    && has "unknown key" (z.checkDocs { inherit catalog; docs."tank/data".color = "red"; })
    && has "content must be" (z.checkDocs { inherit catalog; docs."tank/data".content = "maybe"; })
    && has "plain names" (z.checkDocs { inherit catalog; docs."tank/data".allow = [ "a/b" ]; })
  ) "docs")
]
