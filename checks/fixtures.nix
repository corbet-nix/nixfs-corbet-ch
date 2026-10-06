# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/fixtures.nix
#
# Shared fixtures and eval helpers for the nixfs eval tests. Extracted verbatim
# from checks/default.nix (same bindings, same comments); property files receive
# what they need as explicit plain function arguments. lib/catalogue.nix stays
# whole -- the cohesive catalogue data is not fragmented for a line count.
{
  pkgs,
  lib,
  nixpkgs,
  system,
  nixosModule,
  archModule,
  systemManagerLib,
}:

let
  catalogue = import ../lib/catalogue.nix { };
  resolve = import ../lib/resolve.nix { inherit lib; };

  withName = table: lib.mapAttrsToList (n: v: v // { name = n; }) table;

  fsNames = lib.attrNames catalogue.filesystems;
  toolGroups = lib.attrNames catalogue.tools;

  allFsEntries = lib.unique (lib.concatMap (k: withName catalogue.filesystems.${k}.packages) fsNames);
  allToolEntries = lib.unique (lib.concatMap (g: withName catalogue.tools.${g}.packages) toolGroups);
  allCatalogueEntries = lib.unique (allFsEntries ++ allToolEntries);

  allFsPackages = lib.unique (map (t: t.nixpkgs) allFsEntries);
  allToolPackages = lib.unique (map (t: t.nixpkgs) allToolEntries);
  allCataloguePackages = lib.unique (map (t: t.nixpkgs) allCatalogueEntries);

  sorted = lib.sort (a: b: a < b);
  outPathOf = n: (lib.getAttrFromPath (lib.splitString "." n) pkgs).outPath;

  check = name: ok: detail: { inherit name ok detail; };

  repoEntry = {
    name = "repoapp";
    arch = "repoapp";
    nixpkgs = "repoapp";
  };
  aurEntry = {
    name = "aurapp";
    arch = "aurapp";
    aur = true;
    nixpkgs = "aurapp";
  };
  # The shape the real catalogue names by the same `nixpkgs`/`arch` string, so a resolve-level
  # fixture needs its own case where they diverge -- ntfs (ntfs3g/ntfs-3g) proves it happens, but
  # only against the real catalogue; this is the fixture proving the RESOLUTION handles it too.
  divergentEntry = {
    name = "divergentapp";
    arch = "divergent-arch-name";
    nixpkgs = "divergentapp";
  };
  nixpkgsOnlyEntry = {
    name = "onlyapp";
    arch = null;
    nixpkgs = "onlyapp";
  };

  allFixtures = [
    repoEntry
    aurEntry
    divergentEntry
    nixpkgsOnlyEntry
  ];

  # ../modules/nixfs.nix sets `assertions`/`warnings` in its config, options NixOS's own module
  # system declares for it (nixos/modules/misc/assertions.nix) but plain `lib.evalModules` does
  # not. Declared here, inert, purely so the option exists -- none of the policy checks below read
  # either; the real enforcement is exercised through `evalNixos`/`nixosBuildFails` further down,
  # against NixOS's actual assertions machinery.
  assertionOptions = { lib, ... }: {
    options = {
      assertions = lib.mkOption {
        type = lib.types.listOf lib.types.unspecified;
        default = [ ];
      };
      warnings = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
      };
    };
  };

  evalPolicy =
    extraConfig:
    (lib.evalModules {
      modules = [
        ../modules/nixfs.nix
        assertionOptions
        extraConfig
      ];
    }).config;

  policyEverything = evalPolicy { nixfs.filesystems = fsNames; };
  policyEmpty = evalPolicy {
    nixfs.filesystems = [ ];
    nixfs.tools = lib.genAttrs toolGroups (_: {
      enable = false;
    });
  };
  policyOmitHfs = evalPolicy {
    nixfs.filesystems = fsNames;
    nixfs.omit = [ "hfsprogs" ];
  };
  policyOmitNtfs = evalPolicy {
    nixfs.filesystems = fsNames;
    nixfs.omit = [ "ntfs3g" ];
  };

  # ── NixOS backend ────────────────────────────────────────────────────────────────────────
  evalNixos =
    extraConfig:
    (import (nixpkgs + "/nixos/lib/eval-config.nix") {
      inherit system;
      modules = [
        nixosModule
        { nixfs.enable = true; }
        extraConfig
        {
          boot.loader.grub.enable = false;
          fileSystems."/" = {
            device = "none";
            fsType = "tmpfs";
          };
          system.stateVersion = "25.05";
        }
      ];
    }).config;

  # NixOS enforces assertions when `system.build.toplevel` is forced, not on a bare read of
  # `config.assertions` (a passive list). `seq` reaches the wrapping throw without deep-forcing the
  # whole system closure.
  nixosBuildFails =
    extraConfig:
    !(builtins.tryEval (builtins.seq (evalNixos extraConfig).system.build.toplevel true)).success;

  # ── system-manager backend ───────────────────────────────────────────────────────────────
  evalSm =
    extraConfig:
    (systemManagerLib.makeSystemConfig {
      modules = [
        archModule
        { nixfs.enable = true; }
        extraConfig
        { nixpkgs.hostPlatform = system; }
      ];
    }).config;

  # ── Fixtures ─────────────────────────────────────────────────────────────────────────────
  cfg-bare = evalNixos { };

  cfg-everything = evalNixos {
    nixfs.filesystems = fsNames;
  };

  sm-everything = evalSm {
    nixfs.filesystems = fsNames;
  };

  # The constrained host: one filesystem, no generic toolkit at all.
  cfg-minimal = evalNixos {
    nixfs.filesystems = [ "btrfs" ];
    nixfs.tools = lib.genAttrs toolGroups (_: {
      enable = false;
    });
  };

  # The container: no block devices, so no filesystem userland and no toolkit.
  cfg-container = evalNixos {
    nixfs.filesystems = [ ];
    nixfs.tools = lib.genAttrs toolGroups (_: {
      enable = false;
    });
  };

  cfg-omit = evalNixos {
    nixfs.filesystems = fsNames;
    nixfs.omit = [ "hfsprogs" ];
  };
in
{
  inherit
    catalogue
    resolve
    withName
    fsNames
    toolGroups
    allFsEntries
    allToolEntries
    allCatalogueEntries
    allFsPackages
    allToolPackages
    allCataloguePackages
    sorted
    outPathOf
    check
    repoEntry
    aurEntry
    divergentEntry
    nixpkgsOnlyEntry
    allFixtures
    assertionOptions
    evalPolicy
    policyEverything
    policyEmpty
    policyOmitHfs
    policyOmitNtfs
    evalNixos
    nixosBuildFails
    evalSm
    cfg-bare
    cfg-everything
    sm-everything
    cfg-minimal
    cfg-container
    cfg-omit
    ;
}
