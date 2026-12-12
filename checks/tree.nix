# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/tree.nix
#
# The master tree (lib/tree.nix): a well-formed tree passes and resolves a machine's paths; each kind
# of malformed tree is refused with its own message.
{ lib, check }:
let
  tree = import ../lib/tree.nix { inherit lib; };

  good = {
    anchors.fast = {
      path = "/tank";
      medium = "flash";
    };
    volumes.cold.path = "/cold";
    nodes = {
      "apps" = {
        status = "ruled";
        source = "fixture";
        summary = "applications";
      };
      "apps/cache/<kind>" = {
        status = "ruled";
        source = "fixture";
        summary = "refillable caches";
      };
      "apps/cache" = {
        status = "ruled";
        source = "fixture";
        summary = "caches";
      };
      "/cold/backups" = {
        status = "declared";
        source = "fixture";
        summary = "backup target";
      };
    };
    machines = {
      box = {
        anchor = "fast";
        volumes = [ "cold" ];
        nodes = [
          "apps"
          "apps/cache"
          "apps/cache/<kind>"
          "/cold/backups"
        ];
      };
      edge = {
        anchor = null;
        volumes = [ "cold" ];
        nodes = [ "/cold/backups" ];
      };
    };
  };

  refused =
    name: t: needle:
    let
      e = tree.errors t;
    in
    check "tree/refuses-${name}" (lib.any (
      l: lib.hasInfix needle l
    ) e) "expected an error containing '${needle}', got: ${builtins.toJSON e}";

  withNode =
    where: n:
    good
    // {
      nodes = good.nodes // {
        ${where} = n;
      };
    };
  okNode = {
    status = "ruled";
    source = "fixture";
    summary = "x";
  };
  withMachine =
    m:
    good
    // {
      machines = good.machines // {
        bad = m;
      };
    };
in
[
  (check "tree/good-tree-has-no-errors" (tree.errors good == [ ]) (
    builtins.toJSON (tree.errors good)
  ))
  (check "tree/paths-resolve" (
    tree.paths good "box" == [
      "/cold"
      "/cold/backups"
      "/tank/apps"
      "/tank/apps/cache"
      "/tank/apps/cache/<kind>"
    ]
  ) (builtins.toJSON (tree.paths good "box")))
  (refused "uppercase" (withNode "apps/Cache" okNode) "is not lowercase")
  (refused "orphan" (withNode "office/archv" okNode) "its parent 'office' is not a node")
  (refused "unknown-volume" (withNode "/warm/x" okNode) "neither an anchor nor a volume")
  (refused "open-status" (withNode "games" (okNode // { status = "open"; })) "status 'open'")
  (refused "no-source" (withNode "games" (okNode // { source = ""; })) "no source")
  (refused "unknown-tick" (withMachine {
    anchor = "fast";
    nodes = [ "games" ];
  }) "which is not a node")
  (refused "tick-without-parent" (withMachine {
    anchor = "fast";
    nodes = [ "apps/cache" ];
  }) "without its parent")
  (refused "relative-without-anchor" (withMachine {
    anchor = null;
    nodes = [ "apps" ];
  }) "has no anchor")
  (refused "unknown-machine-volume" (withMachine {
    anchor = null;
    volumes = [ "warm" ];
    nodes = [ ];
  }) "volume 'warm' is not declared")
  (refused "volume-not-taken" (withMachine {
    anchor = "fast";
    nodes = [ "/cold/backups" ];
  }) "on a volume it does not take")
  (refused "bad-medium" (
    good
    // {
      anchors.fast = {
        path = "/tank";
        medium = "tape";
      };
    }
  ) "medium 'tape'")
]
