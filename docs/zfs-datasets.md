<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
# Declarative ZFS datasets (design note)

Status: implemented on the branch `zfs-datasets` (design written first, rule A2). Names (`nixfs.zfs`,
`nixfs-zfs`, file names) are working names; the family owner picks final ones.

## Problem

ZFS datasets are the one part of a host that nobody declares. A pool is built once, datasets are
made by hand with `zfs create`, and the properties that matter most (`casesensitivity`,
`normalization`, `utf8only`, `acltype`) cannot be repaired afterwards without recreating the
dataset. Result: two machines meant to look alike drift apart, and a new machine copies whatever
somebody remembers.

## Model

| Piece | What it is | Where it lives |
|---|---|---|
| **Catalog** | One tree per pool: every dataset the fleet knows, with the properties that differ from its parent. The authority for every dataset's properties. Generated once from a live pool, then edited by hand. | the inventory (data, private) |
| **Demand** | The list of dataset names one machine needs, contributed by its class, services and apps. Nothing else is ever created on that machine. | the machine's configuration |
| **Closure** | demand + install list + every ancestor up to the pool root | derived by `lib.zfs` |
| **Mechanism** | validation, resolution, manifest, the converge service, the disko rendering | this repo (public) |

The catalog is parameters, so it is not part of this repository. This repository carries only
generic fixtures for its tests.

## Catalog format

```nix
{
  pools.tank.options = { ashift = "12"; autotrim = "on"; };     # zpool create -o   (disko, install time)
  datasets = {
    "tank" = { properties = { casesensitivity = "mixed"; normalization = "formC"; utf8only = "on";
                               acltype = "nfsv4"; recordsize = "1M"; compression = "zstd"; }; };
    "tank/apps" = { properties = { casesensitivity = "sensitive"; acltype = "posixacl"; }; };
    "tank/apps/data" = { properties.recordsize = "32K"; };
    "tank/apps/data/forgejo" = { };                              # inherits everything
    "tank/apps/containers/k3s/containerd" = { children = "runtime"; };  # software creates the children
  };
}
```

| Entry key | Meaning | Default |
|---|---|---|
| `properties` | ZFS properties (strings, ZFS spelling) that differ from the parent's effective value | `{ }` |
| `type` | `filesystem` or `volume` | `filesystem` |
| `sparse` | thin-provisioned volume (`zfs create -s -V`): no refreservation is taken. Only on a volume; default false | `false` |
| `create` | `auto`, or `manual` (never created by the service, only reported; for datasets that need a human, such as an encrypted one) | `auto` |
| `children` | `managed`, or `runtime` (descendants are made by software and are not reported as unexpected) | `managed` |
| `airbag` | the dataset allowed a `(ref)reservation` of any size: the pool reserve (it does not mount) | `false` |
| `guarantee` | a FLOOR: the dataset may carry a `refreservation` (its own space is held for it, snapshots and descendants excluded), never a quota or refquota. A filesystem that carries one must mount (the airbag is the one that does not); a sparse volume cannot (it holds no space by definition). Excludes `airbag` | `false` |
| `note` | free text | none |

Inheritance follows ZFS: a child starts from the parent's effective properties. These are not
inherited and so are not carried down: `canmount`, `quota`, `refquota`, `reservation`,
`refreservation`, `volsize`, `volblocksize` and the `*_limit` family. `mountpoint` is derived like
ZFS does (parent path plus the child's last segment).

A sparse volume is for cases where overcommit is wanted (many volumes sharing one pool's
free space): nothing is reserved at creation, so writes can fail later when the pool fills.
The default (`sparse = false`) reserves the full `volsize` up front. `sparse` and `volblocksize`
are fixed at creation and can only be changed by recreating the volume; `volsize` may only grow
(a shrink is reported as `manual` and never applied). A declared sparse volume that also sets a
`reservation`/`refreservation` other than `none` fails the run, and a live sparse volume whose
`refreservation` is non-zero is reported as drift.

### Floors (`guarantee`)

A floor is a `refreservation`: the space is held for that dataset's OWN data, snapshots and descendants excluded (a `reservation` would
include them, and is not allowed on a guarantee dataset). It is a lower boundary, never an upper one: quota and refquota stay forbidden.
Lowering a floor in the catalog is an ordinary repairable change; RAISING one can fail on a full pool (`size is greater than available
space`): in `apply` mode that is one reported failure for that dataset, the other repairs still run, and the run result is `error`. The
tool also warns, at plan time, when the floors and the airbag of a pool add up to more than a FIFTH of it (`oversubscribed`: the headroom ZFS should keep free anyway; it holds on any pool size), and it names live reservations on datasets the catalog does not declare as airbag or guarantee (`unmanaged reservations`, e.g. one set by hand on an old dataset): those are not counted in the fifth, but not forgotten. On a volume, a
guarantee below the volume's `volsize` is a PARTIAL floor (a thick volume reserves its full `volsize` by itself); a sparse volume cannot be
a guarantee. Nothing inherits a floor: `refreservation` is not inherited, so a child has none unless it declares its own.

## Evaluation-time checks (a failed check fails the build)

| # | Check | Why |
|---|---|---|
| 1 | every demanded name exists in the catalog | a typo must not become a dataset |
| 2 | every catalog key has its parent in the catalog, one pool per name prefix, legal names | the tree is complete |
| 3 | for every dataset in the closure the creation-time properties are fully specified after inheritance: `casesensitivity`, `normalization`, `utf8only`, `acltype` (filesystems); `volsize`, `volblocksize` (volumes) | they cannot be fixed later |
| 4 | property values are strings from the known value sets for the closed enums | catches `true` for `on` |
| 5 | no `quota`/`refquota` other than `none`; `reservation`/`refreservation` other than `none` only on an `airbag` dataset (which must not mount), or a `refreservation` (a floor, never a ceiling) on a `guarantee` dataset | house rule: no ceilings, ever (only lower bounds) |
| 6 | `manual` datasets are not on the install list | disko cannot make them either |
| 7 | the same dataset is not defined by two catalog files | one authority |

## Converge service (Rust, `nixfs-zfs converge`)

Reads the manifest that Nix rendered (closure, parent first, each dataset with its own properties
and its fully resolved effective properties). One systemd oneshot at boot (before the mount pass)
plus an optional timer. Create-only, refuses on doubt.

| Situation | Behaviour |
|---|---|
| dataset missing, `create=auto` | `zfs create -u` with the dataset's own catalog properties **and the creation-time properties and `acltype` set explicitly** (effective values), parent first; volumes use `zfs create -V <volsize>` and add `-s` when `sparse` is set; reads the creation-time properties back and reports `created-wrong` if they differ |
| dataset missing, `create=manual` | reported, never created |
| missing parent that is not demanded | created from the catalog first (the closure contains it) |
| property differs, mutable and on the allow-list | **report-only mode (default): reported, not changed.** `apply` mode: `zfs set` (or `zfs inherit` when the catalog inherits and the live value is local), then re-read and verify |
| property differs, creation-time | reported as `immutable`, never touched |
| property differs, unsafe to change live (`mountpoint`, `canmount`, `acltype`, `readonly`, `longname`, shrinking `volsize`, anything not on the allow-list) | reported as `manual`, never touched, even in `apply` |
| dataset exists, in the catalog, not demanded | reported as `present-undemanded`, untouched |
| dataset exists, not in the catalog (outside a `runtime` subtree) | reported as `unexpected`, untouched; what lies BELOW a `runtime` row is never read (see "How the pools are read") |
| pool missing or not `ONLINE`/`DEGRADED`; a name exists with another type; unparsable output; another run holds the lock | **refuse** that pool (or the run); nothing is created there |
| `destroy`, `rename`, `unmount`, `rollback`, `promote`, `send`/`receive` | never in the code |
| mounting | `zfs create -u` never mounts. After creation the service mounts exactly the datasets it created, only if `canmount=on` and the mountpoint is a path other than `/`, and only when `mountCreated` is on OR the host's mount pass has evidently run (the parent is mounted): a run after boot (timer, deploy) never leaves a new dataset unmounted. A mountpoint directory that already holds files is a **refusal** (a mount would hide them); the dataset stays unmounted. Created datasets are mounted by mountpoint path, shortest first, and never before a declared dataset whose mountpoint is a path ancestor and that is not mounted (the path would be created on the parent filesystem and hidden by the later mount); that one is left to the mount pass with a warning. A parent whose `canmount` cannot be read counts as not mounted. |
| declared mounted, not mounted | a filesystem with `canmount=on` and a path as mountpoint that is not mounted is reported as drift (property `mounted`, class `manual`, never repaired by the tool), unless the host's mount pass has not run yet (the pool root is declared mounted and is not): in early boot nothing is expected to be mounted. The result is then `drift`, so a `--stamp` is not refreshed |

### How the pools are read

The tool never lists a pool recursively. It reads level by level: one `zfs list -d 1` per level of the tree, naming up to 100 datasets
at a time (each dataset and its direct children), starting at the pool root. A dataset that is a `children = "runtime"` row is
recorded but never listed below, so what software made under it (a host whose container runtime left 20,000 layers below one runtime row)
costs nothing, and the cost is bounded by the declared tree: for a catalog of a few hundred datasets nine levels deep, about a dozen listings
naming a few hundred datasets, not one walk of 20,000 more. Strangers (`unexpected`) are found as before anywhere outside a `runtime` subtree,
because a stranger is simply a child that nobody declared and the next level lists it too. A declared dataset that sits below a
`runtime` row (a hand-written catalog may have one) is looked up by its own name. Properties come from `zfs get` of the declared names
in batches of 40, unchanged. The same read feeds the "unmanaged reservations" warning, so reservations below a `runtime` row are, like
everything else there, neither listed nor reported.

A listing that times out (300 s each) names itself in the error: `listing <dataset> at depth 1` (or `<dataset> and N more`).
A dataset that vanishes between two levels is left out, not an error. The code has no `-r` listing and no way to ask for one.

Drift is compared on effective values (after inheritance), not on where a property is stored, so
a redundant local value that equals the inherited one is not drift. Values are canonicalised before
comparing (`1M` = `1048576`, `posixacl` = `posix`, `zstd-3` = `zstd`).

Status: `/var/lib/nixfs-zfs/status.json` (schema 1: result, mode, counts, created, missing, drift
with class and action, refusals, errors, manifest digest, timestamps) written atomically, plus an
optional Prometheus textfile. Exit code: 0 when converged or when drift is only reported, 2 on
refusal or error (`failOnDrift` makes drift fail too).

## Module surface (`nixfs.zfs`)

| Option | Type | Meaning |
|---|---|---|
| `enable` | bool | switch the dataset plane on |
| `catalog` | catalog attrset (merges across files, duplicate keys fail) | the authority |
| `demand` | list of dataset names | what this machine needs; many modules contribute |
| `install` | attrs name → `{ mountpoint }` | the subset disko creates at install time (implied demand) |
| `mode` | `report` (default) or `apply` | whether mutable drift is repaired |
| `create` | bool, default true | allow creation of missing datasets |
| `interval` | systemd calendar string or null | periodic drift report |
| `failOnDrift` | bool | drift makes the unit fail |
| `applyOnly` | list | classes apply mode may repair (empty = all mutable drift); `"floor"` = refreservation of a guarantee dataset, every other drift stays reported; not combinable with `failOnDrift` (asserted); creation stays governed by `create`; removing a floor from the catalog does not release it on such a host (the `unmanaged reservations` warning names it: clear it by hand or run once in full apply mode) |
| `statusDir`, `prometheusFile` | path / null | status output |
| `package` | package | the tool (built from this repo with the consumer's `pkgs`) |
| `manifest`, `closure`, `disko` | read-only | what the service reads; the demanded closure; `disko.devices.zpool.<pool>` attribute sets to wire |

The disko part is a plain read-only attribute set. The module never writes `disko.*` itself, so a
host without disko is not forced to import it.

## Tests

| Layer | What |
|---|---|
| Nix eval (`nix flake check`) | catalog resolution, inheritance of non-inherited properties, mountpoint derivation, every failing check above, closure, manifest shape, disko rendering |
| Rust unit tests (`cargo test`) | JSON, canonicalisation, drift classification, apply plan, status |
| NixOS VM tests | create-only; creation-time properties correct at create; drift reported not fixed; apply mode fixes only the allow-list; unknown demand refused; a child under a missing parent creates the parent; the airbag reserve holds back space and releases it; a dataset outside the demand is untouched |

## Implementation notes

### Property policy (`lib/zfs-policy.json`, one source for Nix and Rust)

| List | Content |
|---|---|
| `creationOnly` | `casesensitivity`, `normalization`, `utf8only`, `encryption`, `keyformat`, `pbkdf2iters`, `pbkdf2salt`, `volblocksize`: reported as `immutable`, never changed |
| `required` / `explicitAtCreate` | filesystems: `casesensitivity`, `normalization`, `utf8only`, `acltype`; volumes: `volsize`, `volblocksize` (explicit: `volblocksize`). The build fails if one is missing after inheritance; `zfs create` always sets them with `-o` |
| `nonInherited` | `canmount`, `quota`, `refquota`, `reservation`, `refreservation`, `filesystem_limit`, `snapshot_limit`, `volsize`, `volblocksize`, `keylocation`: not carried from parent to child |
| `volumeProperties` | what a volume takes from its parent (compression, checksum, copies, dedup, logbias, caches, sync, readonly, ...); no namespace, ACL or mount properties |
| `neverSet` | `quota`, `refquota`, the `*_limit` family: only `none` is accepted |
| `reservationOnlyOnAirbag` | `reservation`, `refreservation`: only on an `airbag` dataset; `refreservation` also on a `guarantee` dataset |
| `applySafe` | what `apply` mode may change: `recordsize`, `compression`, `sync`, caches, `redundant_metadata`, `logbias`, `copies`, `dedup`, `checksum`, `atime`, `relatime`, `xattr`, `dnodesize`, `exec`, `setuid`, `devices`, `aclmode`, `aclinherit`, `snapdir`, `direct`, `special_small_blocks`, user properties; `volsize` only upwards, the airbag's reservation only on the airbag |

Everything else (`mountpoint`, `canmount`, `acltype`, `readonly`, `longname`, shrinking a volume) is reported as `manual`.

### The tool

```
nixfs-zfs converge --manifest FILE [--apply | --report] [--no-create] [--mount-created]
                   [--status FILE] [--prometheus FILE] [--fail-on-drift] [--lock FILE]
                   [--zfs PATH] [--zpool PATH] [--read-only | --from-dump FILE]
nixfs-zfs catalog  --pool NAME --dump FILE [--zpool-dump FILE] [--runtime-subtree DATASET]...
                   [--keep-user-prefix PREFIX]... [--notes FILE] [--out FILE]
```

`--read-only` makes every mutating call fail inside the tool; `--from-dump` reads a recording
(`zfs get -H -p -o name,property,value,source all -r POOL`) instead of a pool, which is how a catalog is
checked against a recorded pool offline. Exit status: 0 converged or drift only reported, 1 drift with
`--fail-on-drift`, 2 refusal or error, 3 usage.

### Status file (schema 1)

`result` is `ok`, `drift`, `refused` or `error`. `counts` holds `closure`, `demanded`, `present`,
`missing`, `created`, `driftMutable`, `driftManual`, `driftImmutable`, `driftInherited` (consequences of an
ancestor's drift, not counted as roots), `applied`, `presentUndemanded`, `unexpected`, `refusals`, `errors`.
Lists: `created`, `applied` (with `verified`), `missing` (with the reason), `drift` (dataset, property,
want, have, source, class, root, action), `presentUndemanded`, `unexpected`, `refusals`, `errors`,
`warnings`, `notes`; per pool the health and result. `manifestId` is the digest Nix computed for the
manifest, so a status can be matched to the configuration that produced it.

### Verified

| Layer | Result |
|---|---|
| `cargo test` | 40 tests: JSON, canonical values, manifest checks, planner (parent first, drift classes, inherit versus set, refusals, extras, volumes), executor against an in-memory pool (create-only, idempotent, report versus apply, immutables untouched, failed create, created-wrong), catalog generator |
| `nix build .#checks.<system>.eval-tests` | 84 tests, 35 of them for this plane (49 before): resolution, the checks above, closure, manifest, disko rendering, the module through NixOS eval-config |
| `nix build .#zfs-vm-tests` | three VMs (KVM) on real pools (OpenZFS from the pinned nixpkgs): create-only, creation-time properties correct although the live parent disagrees, a child under a missing parent creates the parents, volumes, the airbag (space held back, writes stop with the reserve still free, deleting works), strays and manual datasets untouched, drift reported and not fixed, apply mode repairs only the allow-list and verifies, a missing pool is refused while the other converges |

### Boot ordering: what the tests taught

A service that runs before the mount pass is in early boot, and three ordinary-looking choices broke it. Each is
now guarded by a test.

| Trap | Why | Guard |
|---|---|---|
| default dependencies (`After=basic.target`) on a unit ordered `Before=zfs-mount.service` | closes a cycle through `local-fs.target`; systemd breaks it by deleting other jobs (`sockets.target`, ...) | `DefaultDependencies=false` when `beforeMount`; the VM test reads systemd's own journal for "ordering cycle" |
| `PrivateTmp=` (implicit `After=systemd-tmpfiles-setup.service`) | the same cycle, one hop longer | not used |
| `ProtectHome=`/`ProtectSystem=`/`PrivateTmp=` | a mount namespace of its own: a `zfs mount` made by the unit is invisible to the system | not used; the VM test checks `findmnt` from outside the unit |
| the timer of such a service | a timer is ordered before its service and after `sysinit.target` by default: the cycle again, found by `systemd-analyze verify` on a real machine's unit set | the timer drops its default dependencies exactly when the service has none; the VM test runs with the timer enabled |
