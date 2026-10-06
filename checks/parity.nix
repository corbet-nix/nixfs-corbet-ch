# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/parity.nix
#
# Both backends compute the SAME policy for the same input (claim 3, verbatim
# from checks/default.nix): `nixfs.packageNames`/`archPackages`/`aurPackages`/
# `unavailableOnArch` are facts about a selection, not about which backend
# asked.
{
  lib,
  evalSm,
  evalNixos,
  fsNames,
  toolGroups,
  sorted,
  check,
}:
map
  (
    fixture:
    check "policy-parity/${fixture.name}" (
      let
        sm = (evalSm fixture.config).nixfs;
        nixos = (evalNixos fixture.config).nixfs;
      in
      sorted sm.packageNames == sorted nixos.packageNames
      && sorted sm.archPackages == sorted nixos.archPackages
      && sorted sm.aurPackages == sorted nixos.aurPackages
      && sorted sm.unavailableOnArch == sorted nixos.unavailableOnArch
    ) "the two backends resolved different policy for the same input"
  )
  [
    {
      name = "bare-defaults";
      config = { };
    }
    {
      name = "everything";
      config = {
        nixfs.filesystems = fsNames;
      };
    }
    {
      name = "minimal";
      config = {
        nixfs.filesystems = [ "btrfs" ];
        nixfs.tools = lib.genAttrs toolGroups (_: {
          enable = false;
        });
      };
    }
  ]
