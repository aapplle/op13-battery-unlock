#!/system/bin/sh
case "$0" in */*) MODDIR=${0%/*} ;; *) MODDIR=. ;; esac
exec "$MODDIR/bin/uvctl" post-fs-data
