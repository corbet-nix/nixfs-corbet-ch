# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/resolve.nix
#
# Layer 1 (verbatim from checks/default.nix): ../lib/resolve.nix against
# fixtures, independent of the real catalogue. Includes the `arch = null`
# negative fixture (no Arch source at all), which the real catalogue does not
# happen to have any more.
{
  lib,
  resolve,
  allFixtures,
  repoEntry,
  aurEntry,
  divergentEntry,
  nixpkgsOnlyEntry,
  check,
}:
[
  (check "resolve/arch-excludes-aur-and-nixpkgs-only-entries" (
    resolve.archPackages allFixtures == [
      "repoapp"
      "divergent-arch-name"
    ]
  ) "got: ${builtins.toJSON (resolve.archPackages allFixtures)}")

  (check "resolve/aur-holds-only-aur-entries" (
    resolve.aurPackages allFixtures == [ "aurapp" ]
  ) "got: ${builtins.toJSON (resolve.aurPackages allFixtures)}")

  # A null pacman name must never reach a package list -- `pacman -S` would be handed a literal
  # "null" and fail the whole transaction, taking every other package in the converge with it.
  (check "resolve/arch-and-aur-never-emit-a-null"
    (
      !(builtins.elem null (resolve.archPackages allFixtures))
      && !(builtins.elem null (resolve.aurPackages allFixtures))
    )
    "arch: ${builtins.toJSON (resolve.archPackages allFixtures)} aur: ${builtins.toJSON (resolve.aurPackages allFixtures)}"
  )

  (check "resolve/unavailable-on-arch-reports-the-nixpkgs-only-entry" (
    resolve.unavailableOnArch allFixtures == [ "onlyapp" ]
  ) "got: ${builtins.toJSON (resolve.unavailableOnArch allFixtures)}")

  (check "resolve/unavailable-on-arch-reports-the-catalogue-key-not-a-package-name" (
    resolve.unavailableOnArch [ nixpkgsOnlyEntry ] == [ "onlyapp" ]
  ) "got: ${builtins.toJSON (resolve.unavailableOnArch [ nixpkgsOnlyEntry ])}")

  (check "resolve/unavailable-on-arch-ignores-entries-that-do-have-arch"
    (
      resolve.unavailableOnArch [
        repoEntry
        aurEntry
        divergentEntry
      ] == [ ]
    )
    "got: ${
      builtins.toJSON (
        resolve.unavailableOnArch [
          repoEntry
          aurEntry
          divergentEntry
        ]
      )
    }"
  )

  # THE anti-shadowing invariant, at the resolution level: the entries feeding archPackages/
  # aurPackages and the entries feeding unavailableOnArch partition on the same boolean
  # (`arch == null`), so their identities can never intersect.
  (check "resolve/arch-and-nixpkgs-only-partitions-are-disjoint" (
    let
      namesWithArch = map (t: t.name) (lib.filter (t: t.arch != null) allFixtures);
    in
    lib.intersectLists namesWithArch (resolve.unavailableOnArch allFixtures) == [ ]
  ) "arch-covered names and nixpkgs-only names overlapped")

  (check "resolve/empty-selection-resolves-to-empty-everywhere" (
    resolve.archPackages [ ] == [ ]
    && resolve.aurPackages [ ] == [ ]
    && resolve.unavailableOnArch [ ] == [ ]
  ) "one of the resolve functions returned non-empty on an empty selection")
]
