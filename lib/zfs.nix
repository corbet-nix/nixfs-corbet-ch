# SPDX-License-Identifier: MIT OR Apache-2.0
#
# nixfs.lib.zfs -- the pure half of the declarative ZFS dataset plane.
#
# Everything here is plain Nix over plain data, so it can be tested without a NixOS evaluation and
# used from anywhere (a module, a check, `nix eval`). The mechanism that touches pools is the Rust
# tool in ../tools/nixfs-zfs; this file decides WHAT it is allowed to do.
#
#   catalog   attrset  "<pool>/<path>" -> entry. The authority for every dataset's properties.
#             entry = { properties = { <zfs property> = "<value>"; }; type; create; children; airbag; guarantee; note; }
#             A child states only what differs from its parent (ZFS inheritance), see docs/zfs-datasets.md.
#   demand    list of dataset names one machine needs.
#   closure   demand + install list + every ancestor.
#   manifest  what the tool reads: the closure, parent first, each with its own and its resolved properties.
#
# The property policy (which properties are creation-time, which are never inherited, which may be
# repaired in apply mode) lives in ./zfs-policy.json, read by this file AND compiled into the tool.
{ lib }:

let
  policy = builtins.fromJSON (builtins.readFile ./zfs-policy.json);

  entryKeys = [
    "properties"
    "type"
    "sparse"
    "create"
    "children"
    "airbag"
    "guarantee"
    "note"
  ];

  # What a node document (`docs.<dataset>`) may say. Every key is optional text (or a list of names for `allow`):
  #   purpose  what belongs here; naming  what a child is called; backup  backed up or not; notHere  the common mistake
  #   allow    extra names a layout node may hold besides its child datasets and README.md (declared directories)
  #   content  "free" (the files are the content: never checked) or "layout" (only declared names allowed); default: layout when the dataset has child datasets
  #   readme   "node" (a README.md in the dataset, default), "parent" (an application owns the directory: the text is a line in the parent's README) or "none"
  docKeys = [
    "purpose"
    "naming"
    "backup"
    "notHere"
    "allow"
    "content"
    "readme"
  ];

  # Errors of a docs attrset against a catalog: unknown dataset, unknown key, wrong type or value.
  checkDocs =
    { catalog, docs }:
    lib.concatLists (
      lib.mapAttrsToList (
        n: d:
        lib.optional (!builtins.hasAttr n catalog) "docs: '${n}' is not a dataset of the catalog"
        ++ map (k: "docs.${n}: unknown key '${k}'") (lib.filter (k: !builtins.elem k docKeys) (builtins.attrNames d))
        ++ lib.concatMap (
          k:
          let
            v = d.${k} or null;
          in
          lib.optional (
            builtins.elem k [ "purpose" "naming" "backup" "notHere" ] && v != null && !validValue v
          ) "docs.${n}.${k} must be a non-empty one-line string"
          ++ lib.optional (
            k == "allow" && !(builtins.isList v && builtins.all validPart v)
          ) "docs.${n}.allow must be a list of plain names"
          ++ lib.optional (
            k == "content" && !builtins.elem v [ "free" "layout" ]
          ) "docs.${n}.content must be free or layout"
          ++ lib.optional (
            k == "readme" && !builtins.elem v [ "node" "parent" "none" ]
          ) "docs.${n}.readme must be node, parent or none"
        ) (lib.filter (k: builtins.hasAttr k d) docKeys)
      ) docs
    );

  validPart = v: builtins.isString v && builtins.match "[A-Za-z0-9_.:@-]+" v != null && v != "." && v != "..";

  # ── names ──────────────────────────────────────────────────────────────────────────────────
  parts = name: lib.splitString "/" name;
  poolOf = name: builtins.head (parts name);
  baseOf = name: lib.last (parts name);
  depthOf = name: builtins.length (parts name);
  parentOf =
    name:
    let
      p = parts name;
    in
    if builtins.length p == 1 then null else lib.concatStringsSep "/" (lib.init p);

  # Every prefix of a name, root first: "a/b/c" -> [ "a" "a/b" "a/b/c" ].
  chainOf =
    name:
    let
      p = parts name;
    in
    lib.genList (i: lib.concatStringsSep "/" (lib.take (i + 1) p)) (builtins.length p);

  validName =
    name:
    builtins.isString name
    && builtins.match "[A-Za-z0-9_.:-]+(/[A-Za-z0-9_.:-]+)*" name != null
    && !(builtins.any (c: c == "." || c == "..") (parts name));

  validPropertyName =
    p:
    builtins.match "[a-z][a-z0-9_]*" p != null || builtins.match "[a-z0-9_.-]+:[a-z0-9_.:-]+" p != null;

  validValue = v: builtins.isString v && v != "" && builtins.match ".*[[:cntrl:]].*" v == null;

  # ── entries ────────────────────────────────────────────────────────────────────────────────
  normaliseEntry = entry: {
    properties = entry.properties or { };
    type = entry.type or "filesystem";
    sparse = entry.sparse or false;
    create = entry.create or "auto";
    children = entry.children or "managed";
    airbag = entry.airbag or false;
    guarantee = entry.guarantee or false;
    note = entry.note or null;
  };

  normalise = catalog: lib.mapAttrs (_: normaliseEntry) catalog;

  # ── resolution (inheritance) ───────────────────────────────────────────────────────────────
  # The mountpoint ZFS derives for a child that does not set one.
  derivedMountpoint =
    parentMp: name:
    if lib.hasPrefix "/" parentMp then
      (if parentMp == "/" then "/${baseOf name}" else "${lib.removeSuffix "/" parentMp}/${baseOf name}")
    else
      parentMp;

  # Effective properties of every dataset: the parent's, minus what ZFS does not inherit, with the
  # entry's own on top; the mountpoint derived when the entry does not set one. Lazy and memoised
  # through the attribute set referring to itself.
  resolve =
    catalog:
    let
      norm = normalise catalog;
      self = lib.mapAttrs (
        name: e:
        let
          parent = parentOf name;
          parentEff = if parent == null || !(self ? ${parent}) then { } else self.${parent};
          # A volume has no namespace, mount or ACL: only the properties that apply to a volume
          # flow into it (user properties always do).
          applicable =
            props:
            if e.type == "volume" then
              lib.filterAttrs (k: _: builtins.elem k policy.volumeProperties || lib.hasInfix ":" k) props
            else
              props;
          inherited = applicable (builtins.removeAttrs parentEff policy.nonInherited);
          mountpoint =
            if e.type == "volume" || e.properties ? mountpoint then
              { }
            else if parent == null then
              { mountpoint = "/${name}"; }
            else if parentEff ? mountpoint then
              { mountpoint = derivedMountpoint parentEff.mountpoint name; }
            else
              { };
        in
        inherited // mountpoint // e.properties
      ) norm;
    in
    self;

  # ── closure ────────────────────────────────────────────────────────────────────────────────
  closureOf =
    {
      demand,
      install ? [ ],
    }:
    lib.sort (a: b: a < b) (lib.unique (lib.concatMap chainOf (demand ++ install)));

  # ── checks: each returns a list of error strings ───────────────────────────────────────────
  catalogErrors =
    catalog:
    let
      names = builtins.attrNames catalog;
      norm = normalise catalog;
      eff = resolve catalog;
      nameErrors = lib.concatMap (
        n: lib.optional (!validName n) "catalog: '${n}' is not a valid dataset name"
      ) names;
      parentErrors = lib.concatMap (
        n:
        let
          p = parentOf n;
        in
        lib.optional (
          validName n && p != null && !(catalog ? ${p})
        ) "catalog: '${n}' has no parent '${p}' in the catalog (the tree must be complete)"
      ) names;
      entryErrors = lib.concatMap (
        n:
        let
          e = catalog.${n};
          unknown = lib.filter (k: !(builtins.elem k entryKeys)) (builtins.attrNames e);
          ne = norm.${n};
        in
        lib.optional (!builtins.isAttrs e) "catalog: entry '${n}' is not an attribute set"
        ++
          lib.optional (builtins.isAttrs e && unknown != [ ])
            "catalog: entry '${n}' has unknown key(s) ${lib.concatStringsSep ", " unknown} (allowed: ${lib.concatStringsSep ", " entryKeys})"
        ++ lib.optional (
          builtins.isAttrs e
          && !(builtins.elem ne.type [
            "filesystem"
            "volume"
          ])
        ) "catalog: '${n}' has type '${toString ne.type}' (filesystem or volume)"
        ++ lib.optional (
          builtins.isAttrs e
          && !(builtins.elem ne.create [
            "auto"
            "manual"
          ])
        ) "catalog: '${n}' has create='${toString ne.create}' (auto or manual)"
        ++ lib.optional (
          builtins.isAttrs e
          && !(builtins.elem ne.children [
            "managed"
            "runtime"
          ])
        ) "catalog: '${n}' has children='${toString ne.children}' (managed or runtime)"
        ++ lib.optional (
          builtins.isAttrs e && !builtins.isBool ne.airbag
        ) "catalog: '${n}' airbag must be a boolean"
        ++ lib.optional (
          builtins.isAttrs e && !builtins.isBool ne.guarantee
        ) "catalog: '${n}' guarantee must be a boolean"
        ++ lib.optional (
          builtins.isAttrs e && !builtins.isBool ne.sparse
        ) "catalog: '${n}' sparse must be a boolean"
        ++ lib.optional (
          builtins.isAttrs e && !builtins.isAttrs ne.properties
        ) "catalog: '${n}' properties must be an attribute set"
      ) names;
      propErrors = lib.concatMap (
        n:
        let
          ne = norm.${n};
          props = if builtins.isAttrs ne.properties then ne.properties else { };
        in
        lib.concatMap (
          k:
          let
            v = props.${k};
          in
          lib.optional (!validPropertyName k) "catalog: '${n}' has an invalid property name '${k}'"
          ++ lib.optional (
            !validValue v
          ) "catalog: '${n}' property ${k} must be a non-empty string (write \"on\", not true)"
          ++
            lib.optional (validValue v && policy.enums ? ${k} && !(builtins.elem v policy.enums.${k}))
              "catalog: '${n}' property ${k}='${v}' is not one of ${lib.concatStringsSep ", " policy.enums.${k}}"
          ++ lib.optional (
            validValue v && builtins.elem k policy.neverSet && v != "none"
          ) "catalog: '${n}' sets ${k}='${v}': no quotas, ever (only 'none' is allowed)"
          ++
            lib.optional
              (
                validValue v
                && builtins.elem k policy.reservationOnlyOnAirbag
                && v != "none"
                && !ne.airbag
                && !(ne.guarantee == true && k == "refreservation")
              )
              "catalog: '${n}' sets ${k}='${v}' but is not an airbag dataset and not a guarantee dataset (a floor is a refreservation on a dataset marked guarantee = true; reservations are otherwise allowed only on the pool reserve)"
        ) (builtins.attrNames props)
      ) names;
      airbagErrors = lib.concatMap (
        n:
        let
          ne = norm.${n};
        in
        lib.optional (ne.airbag && ne.type != "filesystem") "catalog: airbag '${n}' must be a filesystem"
        ++ lib.optional (
          ne.airbag && (eff.${n}.mountpoint or "") != "none"
        ) "catalog: airbag '${n}' must not mount (mountpoint = \"none\")"
      ) names;
      # A guarantee is a FLOOR for a dataset (a refreservation: its own space is held for it, descendants and snapshots excluded). Never a ceiling:
      # quota and refquota stay forbidden for everybody (neverSet). It may not also be the airbag; a filesystem that carries one mounts (the
      # airbag is the dataset that does not); a volume carries one only when it is thick (a sparse volume holds no space by definition).
      guaranteeErrors = lib.concatMap (
        n:
        let
          ne = norm.${n};
        in
        lib.optional (ne.guarantee == true && ne.airbag) "catalog: '${n}' is both airbag and guarantee"
        ++ lib.optional (
          ne.guarantee == true && ne.type == "filesystem" && (eff.${n}.mountpoint or "") == "none"
        ) "catalog: guarantee '${n}' must mount (a filesystem with mountpoint none is the airbag's shape)"
        ++ lib.optional (
          ne.guarantee == true && ne.type == "volume" && ne.sparse
        ) "catalog: guarantee '${n}' is a sparse volume (a thin volume holds no space)"
      ) names;
      volumeErrors = lib.concatMap (
        n:
        let
          ne = norm.${n};
          p = parentOf n;
        in
        lib.optional (
          p != null && catalog ? ${p} && (normaliseEntry catalog.${p}).type == "volume"
        ) "catalog: '${n}' is below the volume '${p}'"
        ++ lib.optional (
          ne.type == "filesystem" && (ne.properties ? volsize || ne.properties ? volblocksize)
        ) "catalog: filesystem '${n}' sets volsize or volblocksize"
        ++ lib.optional (ne.type == "filesystem" && ne.sparse) "catalog: filesystem '${n}' sets sparse"
      ) names;
    in
    nameErrors ++ parentErrors ++ entryErrors ++ propErrors ++ airbagErrors ++ guaranteeErrors ++ volumeErrors;

  # The creation-time properties of everything that may be created must be fully specified after
  # inheritance, or a dataset could be made with a value nobody chose.
  requiredErrors =
    catalog: names:
    let
      norm = normalise catalog;
      eff = resolve catalog;
    in
    lib.concatMap (
      n:
      let
        req = policy.required.${norm.${n}.type};
        missing = lib.filter (k: !(eff.${n} ? ${k})) req;
      in
      lib.optional (missing != [ ])
        "dataset '${n}': creation-time propert${
          if builtins.length missing == 1 then "y" else "ies"
        } not specified after inheritance: ${lib.concatStringsSep ", " missing}"
    ) (lib.filter (n: catalog ? ${n}) names);

  demandErrors =
    {
      catalog,
      demand,
      install ? [ ],
    }:
    let
      unknown = lib.filter (n: !(catalog ? ${n})) (lib.unique (demand ++ install));
      norm = normalise catalog;
    in
    map (
      n:
      "demand: '${n}' is not in the catalog (a typo must not become a dataset; add it to the catalog first)"
    ) unknown
    ++ lib.concatMap (
      n:
      lib.optional (
        catalog ? ${n} && norm.${n}.create == "manual"
      ) "install: '${n}' is create=manual and cannot be made at install time"
      ++ lib.optional (
        catalog ? ${n} && norm.${n}.type == "volume"
      ) "install: '${n}' is a volume; only filesystems are made at install time"
    ) install;

  # All checks for one machine.
  check =
    {
      catalog,
      demand,
      install ? [ ],
    }:
    let
      known = lib.filter (n: catalog ? ${n}) (demand ++ install);
    in
    catalogErrors catalog
    ++ demandErrors { inherit catalog demand install; }
    ++ requiredErrors catalog (closureOf {
      demand = known;
      install = [ ];
    });

  # ── catalogs from several files ────────────────────────────────────────────────────────────
  # One authority: the same dataset defined by two files is an error, not a merge.
  mergeCatalogs =
    catalogs:
    let
      all = lib.concatMap builtins.attrNames catalogs;
      dup = lib.unique (lib.filter (n: builtins.length (lib.filter (c: c ? ${n}) catalogs) > 1) all);
    in
    if dup != [ ] then
      throw "nixfs.zfs: dataset(s) defined by more than one catalog: ${lib.concatStringsSep ", " dup}"
    else
      lib.foldl' (a: b: a // b) { } catalogs;

  # ── manifest ───────────────────────────────────────────────────────────────────────────────
  manifest =
    {
      catalog,
      demand,
      install ? [ ],
      mode ? "report",
      create ? true,
      failOnDrift ? false,
      applyOnly ? [ ],
      docs ? { },
      nodes ? { },
    }:
    let
      norm = normalise catalog;
      eff = resolve catalog;
      closure = closureOf { inherit demand install; };
      asked = lib.unique (demand ++ install);
      body = {
        schema = 1;
        inherit mode create failOnDrift applyOnly;
        pools = lib.unique (map poolOf closure);
        datasets = map (n: {
          name = n;
          type = norm.${n}.type;
          sparse = norm.${n}.sparse;
          create = norm.${n}.create;
          children = norm.${n}.children;
          airbag = norm.${n}.airbag;
          guarantee = norm.${n}.guarantee;
          demanded = builtins.elem n asked;
          note = norm.${n}.note;
          own = norm.${n}.properties;
          effective = eff.${n};
        }) closure;
        catalog = lib.sort (a: b: a < b) (builtins.attrNames catalog);
        runtime = lib.filter (n: norm.${n}.children == "runtime") (
          lib.sort (a: b: a < b) (builtins.attrNames catalog)
        );
        # The node documents (README text and the allowed names of a layout node), keyed by dataset name; see docKeys.
        docs = lib.filterAttrs (n: _: builtins.hasAttr n catalog) docs;
        nodes = {
          check = nodes.check or false;
        };
      };
    in
    body // { id = builtins.hashString "sha256" (builtins.toJSON body); };

  # ── disko ──────────────────────────────────────────────────────────────────────────────────
  # The install-time part (the pool and the datasets the installer needs) rendered from the same
  # catalog, as an attribute set for `disko.devices.zpool.<pool>`. Pure data: this library never
  # writes a `disko.*` option itself. `install` maps dataset name -> { mountpoint } for the ones
  # the installer must mount (the file-system path the NixOS configuration wants them at).
  diskoPool =
    {
      catalog,
      pools ? { },
      pool,
      install,
    }:
    let
      norm = normalise catalog;
      eff = resolve catalog;
      names = lib.filter (n: n != pool) (closureOf {
        demand = [ ];
        install = builtins.attrNames install;
      });
      inPool = lib.filter (n: poolOf n == pool) names;
      explicitProps =
        n:
        let
          e = norm.${n};
          extra = lib.genAttrs (lib.filter (k: eff.${n} ? ${k}) policy.explicitAtCreate.${e.type}) (
            k: eff.${n}.${k}
          );
        in
        e.properties // extra;
      relative = n: lib.removePrefix "${pool}/" n;
      rootProps = explicitProps pool;
    in
    {
      type = "zpool";
      options = (pools.${pool} or { options = { }; }).options or { };
      rootFsOptions = rootProps;
      datasets = lib.listToAttrs (
        map (
          n:
          lib.nameValuePair (relative n) (
            {
              type = "zfs_fs";
              options = explicitProps n;
            }
            // lib.optionalAttrs (install ? ${n} && (install.${n}.mountpoint or null) != null) {
              inherit (install.${n}) mountpoint;
            }
          )
        ) inPool
      );
    };
in
{
  inherit
    policy
    parentOf
    poolOf
    chainOf
    validName
    normalise
    resolve
    closureOf
    catalogErrors
    requiredErrors
    demandErrors
    check
    mergeCatalogs
    checkDocs
    docKeys
    manifest
    diskoPool
    ;
}
