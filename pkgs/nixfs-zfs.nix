# SPDX-License-Identifier: MIT OR Apache-2.0
#
# The converge tool, built from this repository with the consumer's own `pkgs` (R9: a module never
# brings its own nixpkgs). The tool has no crate dependencies, so the lock file is empty and the
# build needs no network. The property policy is shared with lib/zfs.nix through
# lib/zfs-policy.json, so both files go into the source tree.
{ lib, rustPlatform }:

rustPlatform.buildRustPackage {
  pname = "nixfs-zfs";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../tools/nixfs-zfs/Cargo.toml
      ../tools/nixfs-zfs/Cargo.lock
      ../tools/nixfs-zfs/src
      ../lib/zfs-policy.json
    ];
  };
  sourceRoot = "source/tools/nixfs-zfs";
  cargoLock.lockFile = ../tools/nixfs-zfs/Cargo.lock;

  # cargo test: the planner, the executor against an in-memory pool, the catalog generator.
  doCheck = true;

  meta = {
    description = "Create-only convergence of ZFS datasets against a declared catalog";
    license = [
      lib.licenses.mit
      lib.licenses.asl20
    ];
    mainProgram = "nixfs-zfs";
    platforms = lib.platforms.linux;
  };
}
