#!/bin/bash
set -e

# Ensure expected subdirectories exist inside the /data bind mount
mkdir -p /data/projects

# Fix ownership of all bind-mounted directories
chown -R blackwire:blackwire \
    /home/blackwire/.mitmproxy \
    /data \
    /app/backend/extensions \
    2>/dev/null || true

# Drop to unprivileged user and exec the application
exec runuser -u blackwire -- "$@"
