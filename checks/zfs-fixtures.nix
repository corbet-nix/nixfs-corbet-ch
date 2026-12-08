# SPDX-License-Identifier: MIT OR Apache-2.0
# checks/zfs-fixtures.nix
#
# A small generic catalog for the pool `tank`, shared by the eval tests and the VM tests. It has
# the shapes that matter: a content tree and a byte-exact tree with different creation-time
# properties, a property-mounted root, a legacy mount, a runtime subtree, a volume, a dataset that
# only the catalog knows, and the airbag.
{
  reserve ? "10M",
}:

{
  pools.tank.options = {
    ashift = "12";
    autotrim = "on";
  };

  datasets = {
    "tank" = {
      properties = {
        casesensitivity = "mixed";
        normalization = "formC";
        utf8only = "on";
        acltype = "nfsv4";
        recordsize = "1M";
        compression = "zstd";
        atime = "off";
        xattr = "sa";
      };
    };

    # The byte-exact tree: different creation-time properties from the root.
    "tank/sys" = {
      properties = {
        casesensitivity = "sensitive";
        normalization = "none";
        utf8only = "off";
        acltype = "posixacl";
        exec = "off";
      };
    };
    "tank/sys/root" = {
      properties = {
        canmount = "noauto";
        mountpoint = "/";
        recordsize = "128K";
      };
    };
    "tank/sys/nix" = {
      properties = {
        mountpoint = "legacy";
        exec = "on";
      };
    };

    # The content tree: inherits the root's creation-time properties.
    "tank/data" = {
      properties.recordsize = "128K";
    };
    "tank/data/app1" = { };
    "tank/data/app2" = {
      properties = {
        recordsize = "16K";
        compression = "lz4";
      };
    };
    "tank/data/app2/sub" = { };

    # Never created by the service.
    "tank/replica" = {
      create = "manual";
      note = "created by zfs receive";
    };

    # Software creates the children.
    "tank/cache" = {
      children = "runtime";
      properties.sync = "disabled";
    };

    "tank/vols" = { };
    "tank/vols/v1" = {
      type = "volume";
      properties = {
        volsize = "8M";
        volblocksize = "16K";
        compression = "lz4";
      };
    };
    "tank/vols/thin" = {
      type = "volume";
      sparse = true;
      properties = {
        volsize = "8M";
        volblocksize = "16K";
        compression = "lz4";
      };
    };

    # The pool reserve: the only dataset that may hold a reservation.
    "tank/reserve" = {
      airbag = true;
      properties = {
        mountpoint = "none";
        refreservation = reserve;
      };
    };
  };
}
