# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/install-arch.nix
#
# Claim 6 (verbatim from checks/default.nix results): THE anti-shadowing
# property -- the Arch backend installs from nixpkgs ONLY the entries Arch has
# nothing for at all, and never an entry pacman or the AUR already covers.
# This is the check that fails when the split is broken -- see this file's own
# header in checks/default.nix. For today's real catalogue that sharpens to an
# absolute: unavailableOnArch is empty, so NO nixfs package should be installed
# from nixpkgs on an Arch host at all.
{
  lib,
  sm-everything,
  outPathOf,
  check,
}:
[
  # --- 6. THE anti-shadowing property: the Arch backend installs from nixpkgs ONLY the -----
  #        entries Arch has nothing for at all, and never an entry pacman or the AUR already
  #        covers. This is the check that fails when the split is broken -- see this file's own
  #        header. For today's real catalogue that sharpens to an absolute: unavailableOnArch is
  #        empty (every entry has a live Arch source), so NO nixfs package should be installed
  #        from nixpkgs on an Arch host at all.
  (check "install/arch-backend-installs-nothing-from-nixpkgs-today"
    (
      let
        smInstalledOutPaths = map (p: p.outPath) sm-everything.environment.systemPackages;
        nixfsOutPaths = map outPathOf sm-everything.nixfs.packageNames;
      in
      lib.intersectLists nixfsOutPaths smInstalledOutPaths == [ ]
    )
    "the arch backend installed at least one nixfs package from nixpkgs, but every entry in today's catalogue has a live Arch source (official repo or AUR)"
  )

  # The general mechanism, kept alongside the sharpened claim above: whatever ends up in
  # unavailableOnArch (empty today, real for a fixture in resolveChecks) is exactly what gets
  # installed from nixpkgs -- containment, not exact equality, since system-manager's own
  # baseline (bash-interactive, nologin, ...) is in environment.systemPackages too.
  (check "install/arch-backend-installs-every-nixpkgs-only-entry" (
    let
      installedOutPaths = map (p: p.outPath) sm-everything.environment.systemPackages;
    in
    lib.all (n: lib.elem (outPathOf n) installedOutPaths) sm-everything.nixfs.unavailableOnArch
  ) "arch backend did not install every unavailableOnArch entry")

  (check "install/arch-backend-never-installs-an-entry-pacman-or-the-aur-already-has" (
    let
      smInstalledOutPaths = map (p: p.outPath) sm-everything.environment.systemPackages;
      archOrAurCoveredNixpkgsNames = lib.filter (
        n: !(lib.elem n sm-everything.nixfs.unavailableOnArch)
      ) sm-everything.nixfs.packageNames;
    in
    lib.all (n: !(lib.elem (outPathOf n) smInstalledOutPaths)) archOrAurCoveredNixpkgsNames
  ) "the arch backend installed a package from nixpkgs that pacman or the AUR already covers")

  (check "install/arch-backend-publishes-aurPackages-for-hfsprogs"
    (lib.elem "hfsprogs" sm-everything.nixfs.aurPackages)
    "aurPackages: ${builtins.toJSON sm-everything.nixfs.aurPackages}"
  )

  (check "install/arch-backend-publishes-archPackages-for-a-normal-entry"
    (lib.elem "e2fsprogs" sm-everything.nixfs.archPackages)
    "archPackages: ${builtins.toJSON sm-everything.nixfs.archPackages}"
  )
]
