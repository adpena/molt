#!/bin/bash
# Molt farm slot filesystems: one bounded ext4 filesystem per farm worker slot.
# Owner: docs/design/storage_authority.md, "Store, workspace and budget" (WORKSPACE bound).
# Bound: the image size given at install. End: `molt-farm-slots.sh remove`, when the host
# profile is replaced. Root is needed only to attach and mount; the images belong to the
# farm user. A slot is thin: the image is sparse and the mount discards, so the size is a
# cap on one run's bytes and never an allocation. Freed blocks return to the host volume.
#
#   install ROOT OWNER COUNT BYTES   create images, install this script and its unit, mount
#   mount   ROOT COUNT               attach and mount every slot (run by the unit at boot)
#   umount  ROOT COUNT               unmount and detach every slot
#   status  ROOT COUNT               print each slot's device, direct-I/O flag and size
#   remove  ROOT COUNT               unmount, disable the unit, delete images and mount points
set -euo pipefail
UNIT=/etc/systemd/system/molt-farm-slots.service
BIN=/usr/local/sbin/molt-farm-slots
cmd=${1:?command}; root=${2:?slot root}
img() { printf '%s/.images/slot-%s.img' "$root" "$1"; }
attach() { # print the loop device of slot $1, attaching it if needed
  local dev; dev=$(losetup --noheadings --output NAME --associated "$(img "$1")" | head -n1)
  [ -n "$dev" ] || dev=$(losetup --find --show --direct-io=on "$(img "$1")")
  printf '%s' "$dev"
}
do_mount() {
  local i dev
  for ((i = 0; i < $1; i++)); do
    if mountpoint -q "$root/$i"; then
      # A slot mounted before the thin rule keeps every block it ever touched.
      findmnt --noheadings --output OPTIONS "$root/$i" | tr ',' '\n' | grep -qx discard \
        || { fstrim "$root/$i"; mount -o remount,discard "$root/$i"; }
      continue
    fi
    dev=$(attach "$i")
    mount -t ext4 -o noatime,nodev,nosuid,discard "$dev" "$root/$i" || { losetup --detach "$dev"; exit 1; }
  done
}
do_umount() {
  local i dev
  for ((i = 0; i < $1; i++)); do
    mountpoint -q "$root/$i" || continue
    dev=$(findmnt --noheadings --output SOURCE "$root/$i")
    umount "$root/$i"; losetup --detach "$dev"
  done
}
case $cmd in
install)
  owner=${3:?owner}; count=${4:?count}; bytes=${5:?bytes}
  ids=$(id -u "$owner"):$(id -g "$owner")
  custody=$(dirname "$root")   # the custody root must already exist and belong to the owner
  [ "$(stat -c %U "$custody" 2>/dev/null)" = "$owner" ] || {
    echo "refused: $custody is not an existing directory owned by $owner" >&2; exit 2; }
  install -d -o "$owner" -g "$owner" -m 0755 "$root" "$root/.images"
  for ((i = 0; i < count; i++)); do
    install -d -o "$owner" -g "$owner" -m 0755 "$root/$i"
    [ -e "$(img "$i")" ] && continue          # never re-make an existing slot
    runuser -u "$owner" -- truncate -s "$bytes" "$(img "$i")"
    runuser -u "$owner" -- chmod 0600 "$(img "$i")"
    runuser -u "$owner" -- mkfs.ext4 -q -F -m 0 -L "molt-slot-$i" \
      -E "root_owner=$ids,lazy_itable_init=1,lazy_journal_init=1" "$(img "$i")"
  done
  [ "$0" -ef "$BIN" ] || install -o root -g root -m 0755 "$0" "$BIN"
  cat > "$UNIT" <<UNITEOF
[Unit]
Description=Molt farm slot filesystems ($count under $root)
RequiresMountsFor=$root

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=$BIN mount $root $count
ExecStop=$BIN umount $root $count

[Install]
WantedBy=multi-user.target
UNITEOF
  systemctl daemon-reload
  systemctl enable --now molt-farm-slots.service
  ;;
mount) do_mount "${3:?count}" ;;
umount) do_umount "${3:?count}" ;;
status)
  for ((i = 0; i < ${3:?count}; i++)); do
    mountpoint -q "$root/$i" || { echo "slot $i: NOT MOUNTED at $root/$i"; continue; }
    dev=$(findmnt --noheadings --output SOURCE "$root/$i")
    echo "slot $i: $dev dio=$(losetup --noheadings --output DIO "$dev" | tr -d ' ') $(df -B1 --output=size,used,avail "$root/$i" | tail -n1 | awk '{printf "size=%s used=%s avail=%s", $1, $2, $3}') image_allocated=$(du -B1 "$(img "$i")" | cut -f1) owner=$(stat -c %U "$root/$i")"
  done ;;
remove)
  systemctl disable --now molt-farm-slots.service 2>/dev/null || do_umount "${3:?count}"
  rm -f "$UNIT" "$BIN"; systemctl daemon-reload
  for ((i = 0; i < ${3:?count}; i++)); do rm -f "$(img "$i")"; rmdir "$root/$i"; done
  rmdir "$root/.images" "$root" ;;
*) echo "unknown command: $cmd" >&2; exit 2 ;;
esac
