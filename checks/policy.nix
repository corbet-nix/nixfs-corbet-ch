# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/policy.nix
#
# Layer 2a (verbatim from checks/default.nix): ../modules/nixfs.nix (policy
# only) against the REAL catalogue, via lib.evalModules -- cheap enough to run
# without a full NixOS or system-manager evaluation, for the option-wiring
# claims that do not depend on either backend's installer.
{
  lib,
  sorted,
  allCatalogueEntries,
  policyEverything,
  policyEmpty,
  policyOmitHfs,
  policyOmitNtfs,
  check,
}:
[
  # ── the ntfs name divergence, against the real catalogue ────────────────────────────────
  (check "module/ntfs-nixpkgs-name-differs-from-arch-name"
    (
      lib.elem "ntfs3g" policyEverything.nixfs.packageNames
      && lib.elem "ntfs-3g" policyEverything.nixfs.archPackages
      && !(lib.elem "ntfs3g" policyEverything.nixfs.archPackages)
      && !(lib.elem "ntfs-3g" policyEverything.nixfs.packageNames)
    )
    "packageNames: ${builtins.toJSON policyEverything.nixfs.packageNames}, archPackages: ${builtins.toJSON policyEverything.nixfs.archPackages}"
  )

  # ── hfs: AUR, not an official repo -- in aurPackages, absent from BOTH archPackages and ────
  #        unavailableOnArch, because the AUR is a real Arch source, not a fallback to nixpkgs.
  (check "module/hfs-is-aur-covered-not-official-repo-not-nixpkgs-only"
    (
      lib.elem "hfsprogs" policyEverything.nixfs.aurPackages
      && !(lib.elem "hfsprogs" policyEverything.nixfs.archPackages)
      && !(lib.elem "hfsprogs" policyEverything.nixfs.unavailableOnArch)
    )
    "aurPackages: ${builtins.toJSON policyEverything.nixfs.aurPackages}, archPackages: ${builtins.toJSON policyEverything.nixfs.archPackages}, unavailableOnArch: ${builtins.toJSON policyEverything.nixfs.unavailableOnArch}"
  )

  # ── a normal entry is the mirror image: in archPackages, never in the nixpkgs-only list ──
  (check "module/an-ordinary-entry-is-arch-covered-not-nixpkgs-only"
    (
      lib.elem "e2fsprogs" policyEverything.nixfs.archPackages
      && !(lib.elem "e2fsprogs" policyEverything.nixfs.unavailableOnArch)
    )
    "archPackages: ${builtins.toJSON policyEverything.nixfs.archPackages}, unavailableOnArch: ${builtins.toJSON policyEverything.nixfs.unavailableOnArch}"
  )

  # ── the anti-shadowing invariant again, wired through the actual module this time ───────
  (check "module/arch-covered-and-nixpkgs-only-entries-never-overlap" (
    let
      namesWithArch = map (t: t.name) (lib.filter (t: t.arch != null) policyEverything.nixfs.want);
    in
    lib.intersectLists namesWithArch policyEverything.nixfs.unavailableOnArch == [ ]
  ) "an entry's name appeared both among arch-covered entries and in unavailableOnArch")

  # ── omit reaches BOTH channels for the entry it names, whichever channel that entry uses ─
  (check "module/omit-removes-an-aur-covered-entry-from-both-its-lists"
    (
      !(lib.elem "hfsprogs" policyOmitHfs.nixfs.packageNames)
      && !(lib.elem "hfsprogs" policyOmitHfs.nixfs.aurPackages)
    )
    "packageNames: ${builtins.toJSON policyOmitHfs.nixfs.packageNames}, aurPackages: ${builtins.toJSON policyOmitHfs.nixfs.aurPackages}"
  )

  (check "module/omit-removes-an-arch-covered-entry-from-both-its-lists"
    (
      !(lib.elem "ntfs3g" policyOmitNtfs.nixfs.packageNames)
      && !(lib.elem "ntfs-3g" policyOmitNtfs.nixfs.archPackages)
    )
    "packageNames: ${builtins.toJSON policyOmitNtfs.nixfs.packageNames}, archPackages: ${builtins.toJSON policyOmitNtfs.nixfs.archPackages}"
  )

  # ── selecting nothing yields nothing, on every list this module publishes ────────────────
  (check "module/empty-selection-resolves-to-empty-lists" (
    policyEmpty.nixfs.want == [ ]
    && policyEmpty.nixfs.packageNames == [ ]
    && policyEmpty.nixfs.archPackages == [ ]
    && policyEmpty.nixfs.aurPackages == [ ]
    && policyEmpty.nixfs.unavailableOnArch == [ ]
  ) "want: ${builtins.toJSON policyEmpty.nixfs.want}")

  # ── the catalogue's own shape, so a future edit cannot silently break the above ─────────
  # Every entry must carry a nixpkgs name -- nixfs has no third channel like nixoffice's
  # Flatpak, so an entry with neither `arch` nor `nixpkgs` would be undeliverable everywhere.
  (check "catalogue/every-entry-has-a-nixpkgs-name" (lib.all (
    t: t.nixpkgs != null
  ) allCatalogueEntries) "catalogue has an entry with no nixpkgs name at all")

  # ── claim 4, sharpened for TODAY's catalogue: every entry has a live Arch source ────────
  # (official repo or AUR), so nothing needs to fall back to nixpkgs on an Arch host at all.
  # This is a fact about the current catalogue, not about the resolution mechanism -- the
  # mechanism keeping `arch = null` alive is proven separately, by fixture, in `resolveChecks`.
  (check "catalogue/every-entry-has-a-live-arch-source-today"
    (policyEverything.nixfs.unavailableOnArch == [ ])
    "unavailableOnArch: ${builtins.toJSON policyEverything.nixfs.unavailableOnArch} -- an entry has neither an official-repo nor an AUR package"
  )

  # ── archPackages ++ aurPackages therefore covers the WHOLE selection, entry for entry ────
  (check "module/arch-and-aur-together-cover-the-whole-catalogue-today"
    (
      let
        archCoveredNames = map (t: t.name) (lib.filter (t: t.arch != null) policyEverything.nixfs.want);
        allNames = map (t: t.name) policyEverything.nixfs.want;
      in
      sorted archCoveredNames == sorted allNames
    )
    "an entry in nixfs.want has no Arch source (official repo or AUR) even though unavailableOnArch is empty"
  )
]
