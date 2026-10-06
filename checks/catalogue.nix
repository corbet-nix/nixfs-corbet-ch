# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/catalogue.nix
#
# Claim 1 (verbatim from checks/default.nix results): the catalogue still
# resolves, on BOTH channels. Plus the ZFS guard: ZFS userland must track the
# loaded kernel module, so it can only come from whatever provides that module.
{
  lib,
  pkgs,
  catalogue,
  allCataloguePackages,
  check,
}:
[
  # --- 1. the catalogue still resolves, on both channels ------------------------------
  (check "catalogue/every-nixpkgs-name-exists-in-nixpkgs"
    (lib.all (n: lib.hasAttrByPath (lib.splitString "." n) pkgs) allCataloguePackages)
    "missing from this nixpkgs: ${
      lib.concatStringsSep ", " (
        lib.filter (n: !(lib.hasAttrByPath (lib.splitString "." n) pkgs)) allCataloguePackages
      )
    }"
  )

  # ZFS userland must track the loaded kernel module, so it can only come from whatever provides
  # that module. This check exists so that adding it here later is a deliberate, visible act
  # rather than a plausible-looking one-line addition to the filesystem table.
  (check "catalogue/no-zfs-entry"
    (!(catalogue.filesystems ? "zfs") && !(lib.any (p: lib.hasPrefix "zfs" p) allCataloguePackages))
    "the catalogue names ZFS userland; it must come from whatever provides the kernel module (boot.zfs on NixOS), never from here -- see lib/catalogue.nix"
  )
]
