# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/default.nix
#
# EVAL-TIME tests, two layers (headers preserved from the pre-split file):
#
#   1. ../lib/resolve.nix driven with FIXTURE entry tables -- every branch of the channel
#      resolution, including an `arch = null` entry (no Arch source at all, official repo or AUR),
#      which the real catalogue does not happen to have any more: every entry today has a live Arch
#      source, and `hfsprogs`'s is the AUR. Same reasoning as the sibling nixoffice's version of
#      this split: a resolution tested only through today's real catalogue can only be tested
#      against the entry shapes that catalogue happens to contain.
#
#   2. ../modules/nixfs.nix, ../modules/install.nix and ../modules/arch.nix evaluated for real --
#      through NixOS's own eval-config.nix on one side and system-manager's own makeSystemConfig on
#      the other -- and inspected for what they RENDER. Nothing here says anything about a booted
#      machine; the claims under test are about selection and installation, and both are entirely
#      eval-time properties.
#
# Thin assembly: shared fixtures/helpers live in ./fixtures.nix; each coherent
# property group lives in its own file (same names, same details, same order as
# before). This file only concatenates them in the original order and exposes
# the single `eval-tests` derivation, unchanged. lib/catalogue.nix stays whole.
#
# The claims worth failing CI over:
#
#   1. catalogue.nix: the catalogue still resolves, on BOTH channels + no ZFS.
#   2. defaults.nix: the defaults are what the module says they are.
#   3. parity.nix: the two backends compute the SAME policy.
#   4. install-arch.nix: NO PACKAGE IS INSTALLED TWICE (anti-shadowing).
#
{
  pkgs,
  lib,
  nixpkgs,
  system,
  nixosModule,
  zfsModule,
  archModule,
  systemManagerLib,
}:

let
  fixtures = import ./fixtures.nix {
    inherit
      pkgs
      lib
      nixpkgs
      system
      nixosModule
      archModule
      systemManagerLib
      ;
  };

  catalogueChecks = import ./catalogue.nix {
    inherit lib pkgs;
    inherit (fixtures) catalogue allCataloguePackages check;
  };

  defaultsChecks = import ./defaults.nix {
    inherit lib;
    inherit (fixtures)
      cfg-bare
      sm-everything
      allToolPackages
      allFsPackages
      sorted
      check
      ;
  };

  filesystemsChecks = import ./filesystems.nix {
    inherit lib;
    inherit (fixtures)
      cfg-bare
      cfg-minimal
      cfg-everything
      allCataloguePackages
      catalogue
      evalNixos
      sorted
      check
      ;
  };

  constrainedChecks = import ./constrained.nix {
    inherit (fixtures) cfg-minimal cfg-container check;
  };

  installNixosChecks = import ./install-nixos.nix {
    inherit lib pkgs;
    inherit (fixtures)
      cfg-everything
      evalNixos
      fsNames
      outPathOf
      check
      ;
  };

  installArchChecks = import ./install-arch.nix {
    inherit lib;
    inherit (fixtures) sm-everything outPathOf check;
  };

  omitChecks = import ./omit.nix {
    inherit lib;
    inherit (fixtures)
      cfg-omit
      cfg-everything
      fsNames
      nixosBuildFails
      check
      ;
  };

  resolveChecks = import ./resolve.nix {
    inherit lib;
    inherit (fixtures)
      resolve
      allFixtures
      repoEntry
      aurEntry
      divergentEntry
      nixpkgsOnlyEntry
      check
      ;
  };

  policyChecks = import ./policy.nix {
    inherit lib;
    inherit (fixtures)
      sorted
      allCatalogueEntries
      policyEverything
      policyEmpty
      policyOmitHfs
      policyOmitNtfs
      check
      ;
  };

  singleGroupOffChecks = import ./tools-groups.nix {
    inherit lib;
    inherit (fixtures)
      evalNixos
      cfg-bare
      catalogue
      toolGroups
      sorted
      check
      ;
  };

  policyParityChecks = import ./parity.nix {
    inherit lib;
    inherit (fixtures)
      evalSm
      evalNixos
      fsNames
      toolGroups
      sorted
      check
      ;
  };

  zfsChecks = import ./zfs.nix {
    inherit
      lib
      pkgs
      nixpkgs
      system
      ;
    inherit (fixtures) check;
    nixosModule = zfsModule;
  };

  treeChecks = import ./tree.nix {
    inherit lib;
    inherit (fixtures) check;
  };

  results =
    zfsChecks
    ++ treeChecks
    ++ catalogueChecks
    ++ defaultsChecks
    ++ filesystemsChecks
    ++ constrainedChecks
    ++ installNixosChecks
    ++ installArchChecks
    ++ omitChecks
    ++ resolveChecks
    ++ policyChecks
    ++ singleGroupOffChecks
    ++ policyParityChecks;

  failed = builtins.filter (r: !r.ok) results;

  report = lib.concatMapStringsSep "\n" (r: "  - ${r.name}: ${r.detail}") failed;
in
if failed != [ ] then
  throw ''
    nixfs eval-tests FAILED (${toString (builtins.length failed)}/${toString (builtins.length results)}):
    ${report}
  ''
else
  {
    # Depending on `passedCount` forces `results`, so the tests genuinely run under
    # `nix flake check` rather than merely being defined.
    eval-tests =
      pkgs.runCommand "nixfs-eval-tests" { passedCount = toString (builtins.length results); }
        ''
          echo "all $passedCount nixfs eval tests passed"
          touch $out
        '';
  }
