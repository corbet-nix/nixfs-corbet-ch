# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/constrained.nix
#
# Claim 4 (verbatim from checks/default.nix results): the constrained cases
# resolve to what they claim.
{
  cfg-minimal,
  cfg-container,
  check,
}:
[
  # --- 4. the constrained cases resolve to what they claim ----------------------------
  (check "constrained/one-filesystem-no-toolkit" (
    cfg-minimal.nixfs.packageNames == [ "btrfs-progs" ]
  ) "got: ${builtins.toJSON cfg-minimal.nixfs.packageNames}")

  (check "constrained/container-gets-nothing" (
    cfg-container.nixfs.packageNames == [ ]
  ) "got: ${builtins.toJSON cfg-container.nixfs.packageNames}")
]
