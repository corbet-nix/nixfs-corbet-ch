# nixfs

`nixfs` owns two storage concerns for a NixOS fleet. The first is the
filesystem, block-layer and recovery toolchain: each host declares which
on-disk formats it needs userland for, and the module resolves the selection to
the package manager of the host's own platform (nixpkgs on NixOS, pacman/AUR on
Arch, nixpkgs only for entries Arch has nothing for). The second is the
declarative ZFS dataset plane: a catalog of datasets and their properties, a
per-machine demand list, and a create-only convergence service.

It is one of the sibling `nix*` repositories, each owning one concern of the
fleet. This repository owns storage tooling and ZFS datasets; it does not mount
filesystems, export them or scrub pools.

## Toolchain model

`filesystems` is a per-host fact and must be declared. What a host *mounts* is
already handled by NixOS (userland for `fileSystems.*` is installed
automatically, and nixfs does not duplicate it); what a host *meets* — a USB
stick, a disk from another machine, an SD card — cannot be derived from
configuration. On a host whose own distribution is not NixOS, nothing installs
either kind, so list what it mounts there as well.

`tools.*` is the generic storage toolkit (imaging, SMART inspection,
partitioning, volume activation, throughput measurement). It is not specific to
an on-disk format or a machine role, so every group is enabled by default; a
host turns a group off when it genuinely cannot use it.

The catalogue names every entry twice, as a nixpkgs attribute and as an Arch
package. On a NixOS host every selected entry is installed from nixpkgs. On an
Arch host the pacman/AUR names are published for the host's own reconciler and
nixpkgs is used only for entries that have no Arch package at all. No entry is
delivered by both channels on one host.

A selected entry that does not exist in the pinned nixpkgs fails evaluation with
the package name in the message. `omit` is the escape hatch for a package that
is broken or marked insecure upstream; it always produces a warning, and an
omission that would remove nothing is an evaluation error.

ZFS userland is deliberately absent from the toolchain. It must match the
loaded kernel module, so it comes from whatever provides that module
(`boot.zfs` on NixOS); a separately versioned copy from this module would be a
hazard.

## Declarative ZFS datasets

`nixosModules.zfs` adds a separate plane, not part of `nixosModules.default`:

- **catalog**: a tree per pool; the authority for every dataset's properties. A
  child states only what differs from its parent.
- **demand**: the datasets a machine uses. Only these and their ancestors are
  ever created.
- **converge service**: a oneshot systemd unit (plus an optional timer) that
  creates missing datasets, reports drift, and repairs mutable drift only when
  `mode = "apply"`.

Evaluation fails on an unknown demanded name, or on a creation-time property
(`casesensitivity`, `normalization`, `utf8only`, `acltype`) that is not
fully specified after inheritance. The service never destroys, renames or
unmounts anything, never changes a creation-time property of an existing
dataset, and refuses a pool it cannot read. The result is written to
`/var/lib/nixfs-zfs/status.json`, optionally with a Prometheus textfile.

The install-time part (pool options and the datasets the installer needs) is
exposed read-only as `nixfs.zfs.disko.<pool>` for disko; the module never writes
a `disko.*` option itself.

## Quickstart

```nix
{
  inputs.nixfs.url = "git+https://git.corbet.ch/corbet-nix/nixfs-corbet-ch.git?allRefs=1";
}
```

On a NixOS host:

```nix
{
  imports = [ inputs.nixfs.nixosModules.default ];

  nixfs = {
    enable = true;
    filesystems = [ "btrfs" "vfat" "exfat" "ntfs" ];
  };
}
```

On an Arch host running system-manager:

```nix
{
  imports = [ inputs.nixfs.systemManagerModules.default ];

  nixfs = {
    enable = true;
    filesystems = [ "btrfs" "vfat" "exfat" "ntfs" ];
  };

  # In the host's own nixarch configuration:
  nixarch.packages.pacman = config.nixfs.archPackages;
  nixarch.packages.aur = config.nixfs.aurPackages;
}
```

`enable = true` without `filesystems` installs the generic toolkit and no
filesystem userland. To select every format the catalogue knows:

```nix
nixfs.filesystems = inputs.nixfs.lib.allFilesystems;
```

ZFS datasets on a NixOS host:

```nix
{
  imports = [ inputs.nixfs.nixosModules.zfs ];

  boot.supportedFilesystems = [ "zfs" ];

  nixfs.zfs = {
    enable = true;
    catalogs = [ ./catalog/zfs/pool-a.nix ];
    demand = [ "pool-a/apps/data/example" ];
    install."pool-a/system/root".mountpoint = "/";
    # mode = "report";   # default: drift is reported, nothing is changed
  };
}
```

## Options

### `nixfs.*`

Defined in `modules/nixfs.nix`.

| Option | Type | Default | Purpose |
|---|---|---|---|
| `nixfs.enable` | boolean | `false` | Enable the toolchain selection. Installs nothing by itself; a backend module consumes the selection. |
| `nixfs.filesystems` | list of one of `ext`, `vfat`, `exfat`, `ntfs`, `xfs`, `btrfs`, `f2fs`, `hfs`, `udf`, `jfs`, `nilfs` | `[ ]` | On-disk formats this host needs userland for. |
| `nixfs.tools.recovery.enable` | boolean | `true` | Group `recovery`: `ddrescue`, `testdisk`. |
| `nixfs.tools.archiving.enable` | boolean | `true` | Group `archiving`: `fsarchiver`. |
| `nixfs.tools.inspection.enable` | boolean | `true` | Group `inspection`: `smartmontools`, `hdparm`, `sdparm`, `nvme-cli`, `lsscsi`, `sg3_utils`, `pciutils`. |
| `nixfs.tools.partitioning.enable` | boolean | `true` | Group `partitioning`: `gptfdisk`, `parted`. |
| `nixfs.tools.volumes.enable` | boolean | `true` | Group `volumes`: `lvm2`, `mdadm`. |
| `nixfs.tools.throughput.enable` | boolean | `true` | Group `throughput`: `pv`, `fio`. |
| `nixfs.omit` | list of string | `[ ]` | Nixpkgs attribute names to remove from the selection on both channels. Warns while non-empty; an omission that removes nothing fails evaluation. |
| `nixfs.want` | list of attribute set | read-only, internal | Resolved entries consumed by a platform backend. |
| `nixfs.packageNames` | list of string | read-only | The selection as nixpkgs attribute names. |
| `nixfs.archPackages` | list of string | read-only | The selection as official-repository pacman names. |
| `nixfs.aurPackages` | list of string | read-only | The selection as AUR package names (`hfsprogs` today). |
| `nixfs.unavailableOnArch` | list of string | read-only | Selected entries with no Arch package at all, by nixpkgs attribute name. Empty for the current catalogue. |

### `nixfs.zfs.*`

Defined in `modules/zfs.nix`. The service, timer and computed values are only
configured when `nixfs.zfs.enable` is true; the module also asserts that ZFS is
enabled on the host (`config.boot.zfs.enabled`).

| Option | Type | Default | Purpose |
|---|---|---|---|
| `nixfs.zfs.enable` | boolean | `false` | Enable the declarative ZFS dataset plane. |
| `nixfs.zfs.catalogs` | list of path or attribute set | `[ ]` | Catalog files or ready attribute sets. Defining one dataset in two catalogs is an error. |
| `nixfs.zfs.demand` | list of string | `[ ]` | Datasets this machine uses, by full name. Every name must exist in the catalog. |
| `nixfs.zfs.install` | attribute set of submodule | `{ }` | Datasets the installer must create; implicitly demanded. Rendered for disko per pool. |
| `nixfs.zfs.install.<name>.mountpoint` | null or string | `null` | Path at which the installer mounts this dataset. |
| `nixfs.zfs.mode` | one of `"report"`, `"apply"` | `"report"` | `report` records mutable drift without changing it; `apply` repairs drift on an allow-list and verifies it. |
| `nixfs.zfs.create` | boolean | `true` | Create demanded datasets that do not exist. When false, they are reported as missing. |
| `nixfs.zfs.applyOnly` | list of one of `"floor"` | `[ ]` | Restrict `apply` mode to the named drift classes. Empty means all mutable drift. Cannot be combined with `failOnDrift`. |
| `nixfs.zfs.failOnDrift` | boolean | `false` | Make the unit fail when drift or a missing dataset remains. |
| `nixfs.zfs.interval` | null or string | `"daily"` | Systemd calendar expression for the periodic run; `null` for boot-time only. |
| `nixfs.zfs.beforeMount` | boolean | `true` | Order the service before `zfs-mount.service`. |
| `nixfs.zfs.mountCreated` | boolean | `!beforeMount` | After creating a dataset, mount exactly that dataset when its `canmount` is on and its mountpoint is a path other than `/`. |
| `nixfs.zfs.after` | list of string | `[ ]` | Additional units that must have imported the pools before the service runs. |
| `nixfs.zfs.statusFile` | string | `"/var/lib/nixfs-zfs/status.json"` | Where the result of the last run is written atomically. |
| `nixfs.zfs.timeoutStartSec` | string | `"2min"` when `beforeMount`, otherwise `"10min"` | Systemd start timeout for one run. |
| `nixfs.zfs.stampFile` | null or string | `null` | Bare-epoch stamp written only by a fully converged run. |
| `nixfs.zfs.prometheusFile` | null or string | `null` | Also write the result as a Prometheus textfile-collector file. |
| `nixfs.zfs.package` | package | `pkgs.callPackage ../pkgs/nixfs-zfs.nix { }` | The converge tool, built with the evaluation's `pkgs`. |
| `nixfs.zfs.closure` | list of string | read-only | Demand, install list and every ancestor, parent first. |
| `nixfs.zfs.manifest` | attribute set | read-only, internal | The manifest the converge tool reads. |
| `nixfs.zfs.manifestFile` | path | read-only, internal | The manifest as a file in the Nix store. |
| `nixfs.zfs.properties` | attribute set of attribute set of string | read-only | Effective properties (after inheritance) of every catalog dataset. |
| `nixfs.zfs.disko` | attribute set of attribute set | read-only | Per pool, the install-time rendering for `disko.devices.zpool.<pool>`. |

## Outputs

| Output | Contents |
|---|---|
| `nixosModules.policy`, `systemManagerModules.policy` | Option surface and resolved selection; installs nothing. |
| `nixosModules.nixfs`, `nixosModules.default` | NixOS backend: installs every selected entry from nixpkgs via `environment.systemPackages`. |
| `systemManagerModules.nixfs`, `systemManagerModules.default` | system-manager backend: publishes pacman/AUR names and installs from nixpkgs only `unavailableOnArch`. |
| `nixosModules.zfs` | The declarative ZFS dataset plane, converge service and timer. |
| `lib.catalogue` | The filesystem and tool catalogue (data). |
| `lib.resolve` | `archPackages`, `aurPackages` and `unavailableOnArch` over a selection. |
| `lib.allFilesystems` | Every filesystem name the catalogue knows. |
| `lib.zfs` | Catalog resolution, evaluation-time checks, closure, manifest and disko rendering (pure Nix). |
| `packages.<system>.nixfs-zfs` | The Rust converge and catalog tool. |
| `packages.<system>.zfs-vm-tests` | NixOS VM tests of the converge service against real pools. |
| `checks.<system>.eval-tests` | The evaluation-time test suite. |
| `formatter` | `nixfmt-rfc-style`. |

`checks` and `formatter` are declared for `x86_64-linux` only. The modules take
`pkgs` from the consuming evaluation and the catalogue is plain data, so they
resolve on any platform a consumer builds for.

## Family integration

Flake inputs:

- `nixpkgs` — used by `checks` and `formatter`; the modules take `pkgs` from
  the consumer.
- `system-manager` — used by `checks` only; its `nixpkgs` input follows this
  flake's `nixpkgs`.

Sibling `nix*` repositories that list this repository as a flake input:
`nixnas`, `nixrescue` and `nixvault`. The shared data and pure functions they
can consume are `lib.catalogue`, `lib.allFilesystems` and `lib.zfs`, in addition
to the modules and packages above.

## Checks and tests

`checks.<system>.eval-tests` is a single derivation containing 87 eval-time
assertions, 49 for the toolchain and 38 for the ZFS dataset plane. `nix flake
check` builds it. Nothing in this suite boots a machine; every assertion is an
evaluation-time property.

Toolchain assertions:

- The catalogue resolves on both channels and contains no ZFS userland; every
  nixpkgs name exists in the pinned nixpkgs.
- The defaults are as declared: `enable = true` selects the whole toolkit and
  no filesystem userland.
- Declaring a filesystem adds exactly its packages; selecting all filesystems
  covers the whole catalogue; a multi-package entry contributes every package.
- A host with one filesystem and no toolkit resolves to exactly that
  filesystem's package; a container with nothing selected gets nothing.
- The NixOS backend installs every resolved package and installs nothing when
  disabled.
- The Arch backend installs no nixfs package from nixpkgs while every entry has
  an Arch source, installs every `unavailableOnArch` entry, and never installs
  an entry that pacman or the AUR already covers.
- `omit` removes an entry from both channels, warns while non-empty, is silent
  when empty, and fails evaluation for a stale or mistyped entry.
- Channel resolution is exercised against fixtures, including an AUR entry, a
  divergent Arch/nixpkgs name and an entry with no Arch package at all.
- Both backends resolve the same policy for the same input.
- Turning off one tool group removes exactly that group's packages.
- The real catalogue's option wiring: the `ntfs3g`/`ntfs-3g` divergence,
  `hfsprogs` in `aurPackages`, channel partitions disjoint, and every entry
  carrying a nixpkgs name.

ZFS assertions cover catalog resolution and inheritance (including
non-inherited properties, mountpoint derivation and volume property filtering),
every refusal rule, closure construction, manifest shape and digest, disko
rendering, and the module evaluated through NixOS's `eval-config` (service and
timer, report default, boot ordering, timeout, `create`, `apply`, `applyOnly`,
`beforeMount`, `mountCreated`, `interval`, disko exposure, and disabled).

Other test layers:

- Rust unit tests: `cargo test` in `tools/nixfs-zfs`; the package build runs
  them through `doCheck`.
- NixOS VM tests: `nix build .#zfs-vm-tests`. Three nodes run against real
  pools: one in report mode, one in apply mode, and one with a missing pool that
  is refused while the other pools still converge.

CI runs the declared checks through the shared `ccid` runner
(`.ci/ccid.toml`, rendered into `.forgejo/workflows/ci.yml`). The heavy workflow
(`.forgejo/workflows/heavy.yml`) is manual.

## Scope

nixfs installs tools and declares datasets. It does not mount filesystems (the
converge service mounts only a dataset it has just created, and only when asked
to), export anything, scrub anything, or watch anything. Mounting belongs to
native `fileSystems`, sharing to the NFS/CIFS layer, and periodic scrubs to
whatever owns the pool. The ZFS userland stays out of the toolchain; the
converge service uses `config.boot.zfs.package`, matching the loaded kernel
module.

## The master tree of storage locations

`lib.tree` describes one tree of locations for every machine. A tree has
anchors (where it is rooted, one per medium), named volumes beside them, nodes
(each a decided location with the place its decision is recorded) and machines
(each names its anchor and ticks the nodes its roles need). `lib.tree.check`
returns the tree or fails evaluation with every error at once: a segment that
is not lowercase, a node whose parent is not a node, a node on an unknown
volume, a status other than `ruled` or `declared`, a machine that ticks an
unknown node or a node without its parent. `lib.tree.paths tree "<machine>"`
lists the absolute paths that machine ticks. An undecided location is not a
node. The tree itself is inventory data and stays with the consumer.

This is declaration only: nothing is created, mounted or moved from it.

## Roadmap

- Settings per filesystem for each location of the master tree, and the ZFS plane reading its demand from the ticked nodes.

## Licence

Outbound licence is `MIT OR Apache-2.0`. See `LICENSE-MIT` and `LICENSE-APACHE`; every source file carries `SPDX-License-Identifier: MIT OR Apache-2.0`.
