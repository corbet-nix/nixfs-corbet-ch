# SPDX-License-Identifier: MIT OR Apache-2.0
# lib/tree.nix: the master tree of storage locations, as data plus its checks.
#
# One tree for every machine: a machine names the anchor it roots the tree at and ticks the nodes its
# roles need. This file holds no tree of its own; the consumer's inventory does. It only says what a
# tree looks like, refuses a malformed one, and resolves the absolute paths a machine ticks.
#
# A tree is an attribute set:
#
#   {
#     anchors.<name> = { path = "/tank"; medium = "flash"; };   # where the tree is rooted (one per medium)
#     volumes.<name> = { path = "/cold"; };                     # named volumes beside the anchors
#     nodes."<where>" = {                                       # one location
#       status = "ruled";                                       # "ruled" (decided) or "declared" (written, not yet decided)
#       source = "...";                                         # where the decision is recorded
#       summary = "...";                                        # what the location holds
#     };
#     machines.<name> = { anchor = "<anchor name>"; volumes = [ "<volume name>" ]; nodes = [ "<where>" ... ]; };
#   }
#
# `<where>` is a path relative to the anchor (`apps/cache/<kind>`), or an absolute path that starts
# with a volume or an anchor path (`/cold/backups`). A segment written `<word>` is a placeholder: one
# location per value. An undecided location is not a node: it stays out until it is decided.
#
# Declaration only: nothing here creates, mounts or moves anything. Datasets come from the ZFS plane
# (lib/zfs.nix), mounts from the host's own fileSystems.
{ lib }:
let
  statuses = [
    "ruled"
    "declared"
  ];
  media = [
    "flash"
    "disk"
    "smr"
  ];

  segmentOk = s: builtins.match "[a-z0-9][a-z0-9._-]*|<[a-z]+>" s != null;
  topOk = p: builtins.match "/[a-z0-9][a-z0-9._-]*" p != null;

  segmentsOf = where: lib.filter (s: s != "") (lib.splitString "/" where);
  isAbsolute = where: lib.hasPrefix "/" where;
  parentOf =
    where:
    let
      segs = segmentsOf where;
      up = lib.concatStringsSep "/" (lib.init segs);
    in
    if isAbsolute where then "/" + up else up;

  roots =
    tree:
    map (a: a.path) (lib.attrValues (tree.anchors or { }))
    ++ map (v: v.path) (lib.attrValues (tree.volumes or { }));

  # Every error of a tree, as readable lines. An empty list means the tree is well formed.
  errors =
    tree:
    let
      anchors = tree.anchors or { };
      volumes = tree.volumes or { };
      nodes = tree.nodes or { };
      machines = tree.machines or { };
      rootPaths = roots tree;
      isRoot = p: lib.elem p rootPaths;

      topErrors =
        lib.concatLists (
          lib.mapAttrsToList (
            name: a:
            lib.optional (
              !topOk (a.path or "")
            ) "anchor ${name}: path '${a.path or ""}' is not one lowercase top-level directory"
            ++ lib.optional (
              !lib.elem (a.medium or "") media
            ) "anchor ${name}: medium '${a.medium or ""}' is not one of ${lib.concatStringsSep ", " media}"
          ) anchors
          ++ lib.mapAttrsToList (
            name: v:
            lib.optional (
              !topOk (v.path or "")
            ) "volume ${name}: path '${v.path or ""}' is not one lowercase top-level directory"
          ) volumes
        )
        ++ lib.optional (
          lib.length rootPaths != lib.length (lib.unique rootPaths)
        ) "two anchors or volumes share one path";

      nodeErrors = lib.concatLists (
        lib.mapAttrsToList (
          where: n:
          let
            segs = segmentsOf where;
            parent = parentOf where;
            top = "/" + lib.head segs;
          in
          lib.optional (segs == [ ]) "node '${where}': empty path"
          ++ lib.optional (lib.any (s: !segmentOk s)
            segs
          ) "node '${where}': a segment is not lowercase letters, digits, '.', '_', '-' or a <placeholder>"
          ++ lib.optional (lib.hasSuffix "/" where) "node '${where}': trailing slash"
          ++ lib.optional (
            isAbsolute where && !isRoot top
          ) "node '${where}': '${top}' is neither an anchor nor a volume"
          ++ lib.optional (
            isAbsolute where && lib.length segs == 1
          ) "node '${where}': an anchor or volume itself is not a node"
          ++ lib.optional (
            lib.length segs > 1 && !(nodes ? ${parent}) && !(isAbsolute where && isRoot parent)
          ) "node '${where}': its parent '${parent}' is not a node"
          ++ lib.optional (
            !lib.elem (n.status or "") statuses
          ) "node '${where}': status '${n.status or ""}' is not one of ${lib.concatStringsSep ", " statuses}"
          ++ lib.optional ((n.source or "") == "") "node '${where}': no source names the decision"
          ++ lib.optional ((n.summary or "") == "") "node '${where}': no summary"
        ) nodes
      );

      machineErrors = lib.concatLists (
        lib.mapAttrsToList (
          name: m:
          let
            ticked = m.nodes or [ ];
          in
          lib.optional (
            (m.anchor or null) != null && !(anchors ? ${m.anchor})
          ) "machine ${name}: anchor '${m.anchor}' is not declared"
          ++ map (w: "machine ${name}: ticks '${w}', which is not a node") (
            lib.filter (w: !(nodes ? ${w})) ticked
          )
          ++ map (w: "machine ${name}: ticks '${w}' without its parent '${parentOf w}'") (
            lib.filter (w: nodes ? ${w} && nodes ? ${parentOf w} && !lib.elem (parentOf w) ticked) ticked
          )
          ++ map (w: "machine ${name}: ticks the relative node '${w}' but has no anchor") (
            lib.filter (w: (m.anchor or null) == null && !isAbsolute w) ticked
          )
          ++ lib.optional (
            lib.length ticked != lib.length (lib.unique ticked)
          ) "machine ${name}: a node is ticked twice"
          ++ map (v: "machine ${name}: volume '${v}' is not declared") (
            lib.filter (v: !(volumes ? ${v})) (m.volumes or [ ])
          )
          ++ map (w: "machine ${name}: ticks '${w}' on a volume it does not take") (
            lib.filter (
              w:
              isAbsolute w
              && !lib.elem ("/" + lib.head (segmentsOf w)) (
                map (v: (volumes.${v} or { path = ""; }).path) (m.volumes or [ ])
                ++ lib.optional ((m.anchor or null) != null && anchors ? ${m.anchor}) anchors.${m.anchor}.path
              )
            ) ticked
          )
        ) machines
      );
    in
    topErrors ++ nodeErrors ++ machineErrors;

  # The tree itself, or an evaluation error listing everything wrong with it.
  check =
    tree:
    let
      e = errors tree;
    in
    if e == [ ] then
      tree
    else
      throw "nixfs tree: ${toString (lib.length e)} error(s):\n  - ${lib.concatStringsSep "\n  - " e}";

  # The absolute paths a machine ticks (its volumes and its nodes), sorted; placeholders stay as written.
  paths =
    tree: machine:
    let
      m = (check tree).machines.${machine};
      anchorPath = if (m.anchor or null) == null then null else tree.anchors.${m.anchor}.path;
    in
    lib.sort (a: b: a < b) (
      map (v: tree.volumes.${v}.path) (m.volumes or [ ])
      ++ map (w: if isAbsolute w then w else "${anchorPath}/${w}") m.nodes
    );
in
{
  inherit
    statuses
    media
    errors
    check
    paths
    ;
}
