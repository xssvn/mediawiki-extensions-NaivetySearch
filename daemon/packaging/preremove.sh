#!/bin/sh
set -e

if { [ "${1:-}" = "remove" ] || [ "${1:-}" = "0" ]; } && [ -d /run/systemd/system ]; then
    systemctl stop naivety-searchd.service || true
fi
