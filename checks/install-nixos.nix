# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/install-nixos.nix
#
# Claim 5 (verbatim from checks/default.nix results): the NixOS backend
# installs everything from nixpkgs. Containment, not exact equality: a real
# NixOS evaluation carries baseline environment.systemPackages of its own.
{
  lib,
  pkgs,
  cfg-everything,
  evalNixos,
  fsNames,
  outPathOf,
  check,
}:
[
  # --- 5. the NixOS backend installs everything from nixpkgs --------------------------
  # Containment, not exact equality: a real NixOS evaluation carries baseline
  # environment.systemPackages of its own (nano, the installer tools, ...) that have nothing to
  # do with nixfs, so the claim under test is only that nixfs's own resolved set is a subset.
  (check "install/nixos-installs-every-resolved-package" (
    let
      installedOutPaths = map (p: p.outPath) cfg-everything.environment.systemPackages;
    in
    lib.all (n: lib.elem (outPathOf n) installedOutPaths) cfg-everything.nixfs.packageNames
  ) "environment.systemPackages does not contain every resolved package")

  (check "install/nixos-disabled-installs-nothing" (
    let
      cfg = evalNixos {
        nixfs.enable = lib.mkForce false;
        nixfs.filesystems = fsNames;
      };
    in
    !(lib.elem pkgs.ddrescue cfg.environment.systemPackages)
    && !(lib.elem pkgs.hfsprogs cfg.environment.systemPackages)
  ) "nixfs.enable = false still installed the toolchain")
]
