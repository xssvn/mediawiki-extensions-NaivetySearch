#!/bin/sh
set -e

if [ -d /run/systemd/system ]; then
    systemctl daemon-reload
    if [ "${1:-}" = "remove" ] || [ "${1:-}" = "purge" ] || [ "${1:-}" = "0" ]; then
        systemctl disable naivety-searchd.service >/dev/null 2>&1 || true
    fi
fi
