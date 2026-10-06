# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/defaults.nix
#
# Claim 2 (verbatim from checks/default.nix results): the defaults are what
# the module says -- `tools.*` defaults ON, and NO filesystem userland by
# default.
{
  lib,
  cfg-bare,
  sm-everything,
  allToolPackages,
  allFsPackages,
  sorted,
  check,
}:
[
  # --- 2. the defaults are what the module says ---------------------------------------
  # `tools.*` defaults ON: the generic toolkit is not a per-host judgment call, so a host gets
  # it without asking.
  (check "defaults/bare-enable-gives-the-whole-toolkit"
    (sorted cfg-bare.nixfs.packageNames == sorted allToolPackages)
    "got: ${builtins.toJSON (sorted cfg-bare.nixfs.packageNames)}, expected exactly the tool groups: ${builtins.toJSON (sorted allToolPackages)}"
  )

  (check "defaults/fsarchiver-is-in-the-generic-toolkit"
    (
      lib.elem "fsarchiver" cfg-bare.nixfs.packageNames
      && lib.elem "fsarchiver" sm-everything.nixfs.archPackages
    )
    "NixOS packages: ${builtins.toJSON cfg-bare.nixfs.packageNames}, Arch packages: ${builtins.toJSON sm-everything.nixfs.archPackages}"
  )

  # ...and NO filesystem userland, because which formats a host deals with cannot be guessed.
  (check "defaults/bare-enable-gives-no-filesystem-userland"
    (!(lib.any (p: lib.elem p allFsPackages) cfg-bare.nixfs.packageNames))
    "got filesystem packages without any being declared: ${
      builtins.toJSON (lib.filter (p: lib.elem p allFsPackages) cfg-bare.nixfs.packageNames)
    }"
  )
]
