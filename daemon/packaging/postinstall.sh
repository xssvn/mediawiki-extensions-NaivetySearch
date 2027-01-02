#!/bin/sh
set -e

if ! id www-data >/dev/null 2>&1; then
    if ! getent group www-data >/dev/null 2>&1; then
        groupadd --system www-data
    fi
    useradd --system --gid www-data --home-dir /var/lib/naivety-search --no-create-home --shell /usr/sbin/nologin www-data
fi

if [ -d /run/systemd/system ]; then
    systemctl daemon-reload
    systemctl enable naivety-searchd.service
    systemctl restart naivety-searchd.service
fi
