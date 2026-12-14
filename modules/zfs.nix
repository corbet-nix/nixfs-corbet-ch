# SPDX-License-Identifier: MIT OR Apache-2.0
#
# nixfs.zfs -- ZFS datasets as a declared fact.
#
# Three inputs, one mechanism:
#
#   catalogs  the authority for every dataset's properties (data, kept in the inventory)
#   demand    the datasets THIS machine uses (contributed by its class, services and apps)
#   mode      whether mutable drift is only reported (default) or repaired
#
# The module resolves demand + ancestors against the catalogs at EVALUATION time (an unknown name,
# or a creation-time property nobody specified, fails the build) and installs a oneshot service
# that creates what is missing and reports what differs. See ../docs/zfs-datasets.md.
#
# It never writes `disko.*` options: the install-time rendering is exposed read-only as
# `nixfs.zfs.disko.<pool>` for the host to wire (R10: optional backends are never required).
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.nixfs.zfs;
  z = import ../lib/zfs.nix { inherit lib; };

  # Catalog files are paths (imported here) or ready attribute sets.
  load = c: if builtins.isAttrs c then c else import c;
  loaded = map load cfg.catalogs;
  catalog = z.mergeCatalogs (map (c: c.datasets or { }) loaded);
  poolSpecs = lib.foldl' (a: c: a // (c.pools or { })) { } loaded;

  installNames = builtins.attrNames cfg.install;
  errors = z.check {
    inherit catalog;
    demand = cfg.demand;
    install = installNames;
  };
  ok = errors == [ ];

  manifest = z.manifest {
    inherit catalog;
    inherit (cfg) mode create failOnDrift applyOnly docs;
    nodes = cfg.nodes;
    demand = cfg.demand;
    install = installNames;
  };
  docErrors = z.checkDocs { inherit catalog; inherit (cfg) docs; };
  manifestFile = pkgs.writeText "nixfs-zfs-manifest.json" (builtins.toJSON manifest);

  zfsPackage = config.boot.zfs.package;

  installPools = lib.unique (map z.poolOf installNames);
in
{
  options.nixfs.zfs = {
    enable = lib.mkEnableOption "declarative ZFS datasets: a catalog, per-machine demand, and a create-only convergence service";

    catalogs = lib.mkOption {
      type = lib.types.listOf (lib.types.either lib.types.path lib.types.attrs);
      default = [ ];
      example = lib.literalExpression "[ ./catalog/zfs/tank.nix ]";
      description = ''
        Catalog files (or attribute sets) of the form `{ pools.<pool>.options = { ... }; datasets = { "<pool>/<path>" = { properties = { ... }; }; }; }`.
        A dataset defined by two catalogs is an error: there is one authority.

        The catalog is data and belongs to the inventory; this module only reads it.
      '';
    };

    demand = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [
        "tank/apps/data/forgejo"
        "tank/apps/dbs/postgres/pg18"
      ];
      description = ''
        The datasets this machine uses, by full name. Every module that needs a dataset adds its
        own; the lists concatenate. Only these datasets and their ancestors are ever created, and
        every one must exist in the catalog (a name that does not fails the build).
      '';
    };

    install = lib.mkOption {
      default = { };
      example = lib.literalExpression ''{ "tank/system/root".mountpoint = "/"; "tank/system/nix".mountpoint = "/nix"; }'';
      type = lib.types.attrsOf (
        lib.types.submodule {
          options.mountpoint = lib.mkOption {
            type = lib.types.nullOr lib.types.str;
            default = null;
            description = "Where the installer mounts this dataset (the path the NixOS configuration wants it at).";
          };
        }
      );
      description = ''
        The datasets the installer must create (the operating system's own), rendered for disko
        as `nixfs.zfs.disko.<pool>`. They are implicitly demanded. The converge service finds them
        already there and only checks them.
      '';
    };

    mode = lib.mkOption {
      type = lib.types.enum [
        "report"
        "apply"
      ];
      default = "report";
      description = ''
        `report` (the default): property drift is reported in the status file and the journal and
        nothing is changed. `apply`: mutable drift on an allow-list of safe properties is repaired
        (`zfs set` / `zfs inherit`), then re-read and verified. Creation-time properties, mount
        properties and anything unsafe to change on a live dataset are never touched in either mode.
        Missing datasets are created in both modes.
      '';
    };

    create = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Create demanded datasets that do not exist. When false they are only reported as missing.";
    };

    docs = lib.mkOption {
      type = lib.types.attrsOf (lib.types.attrsOf lib.types.anything);
      default = { };
      example = {
        "tank/apps" = {
          purpose = "application state";
          naming = "one folder per application";
        };
      };
      description = ''
        The node documents: what the README.md of a dataset says and which names the node may hold. Keys per dataset: purpose, naming,
        backup, notHere, allow, content, readme (see lib/zfs.nix docKeys). The README text is GENERATED from these and the catalog; nothing is hand-kept.
      '';
    };

    nodes = {
      check = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = ''
          Let every convergence run also compare each layout node with its declaration (declared child datasets, `docs.<name>.allow` and README.md)
          and report every stranger (name, size, age) and every missing or differing README. Report only: it never changes or deletes anything and never blocks the stamp.
        '';
      };
    };

    applyOnly = lib.mkOption {
      type = lib.types.listOf (lib.types.enum [ "floor" ]);
      default = [ ];
      description = ''
        Drift classes that apply mode may repair; every other drift stays reported. Empty means all mutable drift.
        Not combinable with failOnDrift (asserted). Creation of missing datasets stays governed by `create`, it is not drift.
        Removing a floor from the catalog does not release it on such a host: the unmanaged-reservations warning names it; clear it by hand or run once in full apply mode.
        "floor": the refreservation of a `guarantee` dataset. Use with mode = "apply" for a host whose plane must only keep the floors.
      '';
    };

    failOnDrift = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Make the unit fail (exit status 1) when drift or a missing dataset remains. Refusals and errors always fail it.";
    };

    interval = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = "daily";
      description = "systemd calendar expression for a periodic run (a drift report that stays fresh), or null for boot-time only.";
    };

    beforeMount = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Order the service before `zfs-mount.service`, so datasets it creates are mounted by the
        normal mount pass. Switch off on a host whose import of a pool happens after that pass, and
        name the import in `after`.
      '';
    };

    mountCreated = lib.mkOption {
      type = lib.types.bool;
      default = !cfg.beforeMount;
      defaultText = lib.literalExpression "!config.nixfs.zfs.beforeMount";
      description = "After creating a dataset, mount exactly that dataset (only when its canmount is on and its mountpoint a path other than /).";
    };

    after = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [ "import-cold-pool.service" ];
      description = "Further units that must have imported the pools before this service runs.";
    };

    statusFile = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/nixfs-zfs/status.json";
      description = "Where the machine-readable result of the last run is written (atomically).";
    };

    timeoutStartSec = lib.mkOption {
      type = lib.types.str;
      default = if cfg.beforeMount then "2min" else "10min";
      defaultText = lib.literalExpression ''if config.nixfs.zfs.beforeMount then "2min" else "10min"'';
      example = "5min";
      description = ''
        How long one run may take before systemd kills it. When the unit is ordered before `zfs-mount.service` (`beforeMount`), this is also
        the longest the host's mount pass can be held up by a hung run, so the default there is bounded to 2 minutes: a normal run on a
        small remote node takes about 10 to 12 seconds with the full catalog. A host that
        does not order the unit before the mount pass (a large server: 44 s for 445 datasets) keeps the old 10 minutes.
      '';
    };

    stampFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "/var/lib/nixfs-zfs/stamp";
      description = ''
        A bare-epoch stamp, written only by a fully converged run (nothing missing, no drift, no refusal, no error), so a watcher can
        page when it goes stale. A run that is not clean leaves the old stamp alone.
      '';
    };

    prometheusFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "/var/lib/prometheus-node-exporter-text-files/nixfs-zfs.prom";
      description = "Also write the result as a Prometheus textfile-collector file.";
    };

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.callPackage ../pkgs/nixfs-zfs.nix { };
      defaultText = lib.literalExpression "pkgs.callPackage ../pkgs/nixfs-zfs.nix { }";
      description = "The converge tool, built from this repository with this evaluation's pkgs.";
    };

    # ── Computed, read-only ───────────────────────────────────────────────────────────────
    closure = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      readOnly = true;
      description = "Demand, install list and every ancestor: the datasets the service looks after, parent first.";
    };

    manifest = lib.mkOption {
      type = lib.types.attrs;
      readOnly = true;
      internal = true;
      description = "What the converge tool reads.";
    };

    manifestFile = lib.mkOption {
      type = lib.types.path;
      readOnly = true;
      internal = true;
      description = "The manifest as a file in the Nix store.";
    };

    properties = lib.mkOption {
      type = lib.types.attrsOf (lib.types.attrsOf lib.types.str);
      readOnly = true;
      description = ''
        The effective properties (after inheritance) of every dataset in the catalogs, for other
        modules that need a fact about a dataset, such as its mountpoint:

            config.nixfs.zfs.properties."tank/apps/dbs/postgres/shared".mountpoint
      '';
    };

    disko = lib.mkOption {
      type = lib.types.attrsOf lib.types.attrs;
      readOnly = true;
      description = ''
        Per pool, the install-time rendering for `disko.devices.zpool.<pool>`: the pool options, the
        root dataset's `-O` set and the datasets in `install` (and their ancestors) with every
        creation-time property explicit. Wire it yourself:

            disko.devices.zpool.tank = config.nixfs.zfs.disko.tank;
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    nixfs.zfs.closure = if ok then map (d: d.name) manifest.datasets else [ ];
    nixfs.zfs.manifest = if ok then manifest else { };
    nixfs.zfs.manifestFile =
      if ok then manifestFile else pkgs.writeText "nixfs-zfs-manifest-invalid.json" "{}";
    nixfs.zfs.properties = z.resolve catalog;
    nixfs.zfs.disko = lib.genAttrs installPools (
      pool:
      z.diskoPool {
        inherit catalog;
        pools = poolSpecs;
        inherit pool;
        install = lib.filterAttrs (n: _: z.poolOf n == pool) cfg.install;
      }
    );

    assertions = [
      {
        assertion = docErrors == [ ];
        message = "nixfs.zfs.docs: ${lib.concatStringsSep "; " docErrors}";
      }
      {
        assertion = cfg.applyOnly == [ ] || !cfg.failOnDrift;
        message = "nixfs.zfs: failOnDrift cannot be combined with applyOnly: the drift outside the allowed classes stays reported by design, so the unit would fail for ever";
      }
      {
        assertion = ok;
        message = ''
          nixfs.zfs: the dataset declaration is not valid:
          ${lib.concatMapStringsSep "\n" (e: "  - ${e}") errors}
        '';
      }
      {
        assertion = config.boot.zfs.enabled;
        message = "nixfs.zfs needs ZFS on this host (boot.supportedFilesystems = [ \"zfs\" ] or a ZFS file system).";
      }
    ];

    environment.systemPackages = [ cfg.package ];

    systemd.services.nixfs-zfs-converge = {
      description = "Converge ZFS datasets with the declared catalog (create-only)";
      wantedBy = [ "multi-user.target" ];
      after = [ "zfs-import.target" ] ++ cfg.after;
      wants = [ "zfs-import.target" ];
      # Ordered before the mount pass, the unit sits in early boot and must not carry the default
      # dependencies (After=basic.target would close an ordering cycle through local-fs.target, which
      # systemd breaks by deleting other jobs -- found by the VM test, which now watches for it).
      before = lib.optionals cfg.beforeMount [
        "zfs-mount.service"
        "shutdown.target"
      ];
      conflicts = lib.optional cfg.beforeMount "shutdown.target";
      unitConfig = lib.mkIf cfg.beforeMount { DefaultDependencies = false; };
      path = [
        zfsPackage
        pkgs.util-linux
      ];
      # A switch must not re-run it implicitly; the timer and the boot run do the work.
      restartIfChanged = false;
      serviceConfig = {
        Type = "oneshot";
        StateDirectory = "nixfs-zfs";
        RuntimeDirectory = "nixfs-zfs";
        TimeoutStartSec = cfg.timeoutStartSec;
        Nice = 10;
        NoNewPrivileges = true;
        # No ProtectHome/PrivateTmp/ProtectSystem: each puts the unit in a mount namespace of its own, and a
        # `zfs mount` made there (mountCreated) would be invisible to the rest of the system.
        ExecStart = lib.concatStringsSep " " (
          [
            "${cfg.package}/bin/nixfs-zfs"
            "converge"
            "--manifest"
            "${cfg.manifestFile}"
            "--status"
            cfg.statusFile
            "--lock"
            "/run/nixfs-zfs/lock"
            "--zfs"
            "${zfsPackage}/bin/zfs"
            "--zpool"
            "${zfsPackage}/bin/zpool"
          ]
          ++ lib.optionals (cfg.stampFile != null) [
            "--stamp"
            cfg.stampFile
          ]
          ++ lib.optionals (cfg.prometheusFile != null) [
            "--prometheus"
            cfg.prometheusFile
          ]
          ++ lib.optional cfg.mountCreated "--mount-created"
        );
      };
    };

    systemd.timers.nixfs-zfs-converge = lib.mkIf (cfg.interval != null) {
      wantedBy = [ "timers.target" ];
      # A timer is ordered before its service and, by default, after sysinit.target; with the service
      # ordered before the mount pass that closes a cycle (found by systemd-analyze verify on a real
      # machine's unit set). Drop the default dependencies exactly when the service has none.
      before = lib.optionals cfg.beforeMount [
        "timers.target"
        "shutdown.target"
      ];
      conflicts = lib.optional cfg.beforeMount "shutdown.target";
      unitConfig = lib.mkIf cfg.beforeMount { DefaultDependencies = false; };
      timerConfig = {
        OnCalendar = cfg.interval;
        Persistent = true;
        RandomizedDelaySec = "15m";
      };
    };
  };
}
