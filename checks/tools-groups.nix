# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/tools-groups.nix
#
# Turning off exactly one tool group must remove exactly that group's packages
# and nothing else (verbatim from checks/default.nix). One generated check per
# catalogue tool group.
{
  lib,
  evalNixos,
  cfg-bare,
  catalogue,
  toolGroups,
  sorted,
  check,
}:
map (
  g:
  let
    off = evalNixos { nixfs.tools.${g}.enable = false; };
    removed = lib.filter (p: !(lib.elem p off.nixfs.packageNames)) cfg-bare.nixfs.packageNames;
    expected = lib.attrNames catalogue.tools.${g}.packages;
  in
  check "tools/${g}-off-removes-exactly-its-packages" (
    sorted removed == sorted expected
  ) "removed: ${builtins.toJSON (sorted removed)}, expected: ${builtins.toJSON (sorted expected)}"
) toolGroups
