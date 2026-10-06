# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/filesystems.nix
#
# Claim 3 (verbatim from checks/default.nix results): filesystems are additive
# and exact.
{
  lib,
  cfg-bare,
  cfg-minimal,
  cfg-everything,
  allCataloguePackages,
  catalogue,
  evalNixos,
  sorted,
  check,
}:
[
  # --- 3. filesystems are additive and exact ------------------------------------------
  (check "filesystems/declared-set-is-added-exactly" (
    let
      extra = lib.filter (p: !(lib.elem p cfg-bare.nixfs.packageNames)) cfg-minimal.nixfs.packageNames;
    in
    sorted extra == sorted (lib.attrNames catalogue.filesystems.btrfs.packages)
  ) "got: ${builtins.toJSON (sorted cfg-minimal.nixfs.packageNames)}")

  (check "filesystems/all-of-them-covers-every-catalogue-entry"
    (sorted cfg-everything.nixfs.packageNames == sorted allCataloguePackages)
    "unreachable: ${
      builtins.toJSON (
        lib.filter (p: !(lib.elem p cfg-everything.nixfs.packageNames)) allCataloguePackages
      )
    }"
  )

  # A multi-package filesystem entry must contribute all of its packages, not just the first --
  # vfat is the only entry with more than one, so it is the only thing standing between the
  # module and silently dropping mtools or fatresize.
  (check "filesystems/multi-package-entry-contributes-all" (
    let
      cfg = evalNixos { nixfs.filesystems = [ "vfat" ]; };
    in
    lib.all (p: lib.elem p cfg.nixfs.packageNames) [
      "dosfstools"
      "mtools"
      "fatresize"
    ]
  ) "vfat did not contribute all of dosfstools, mtools and fatresize")
]
