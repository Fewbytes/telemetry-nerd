#!/bin/sh
# Write .env with random secrets (keeps an existing .env).
set -eu
cd "$(dirname "$0")"
[ -e .env ] && { echo ".env exists, leaving it"; exit 0; }
r() { openssl rand -hex "$1"; }
w=$(r 16)
umask 077
cat > .env <<EOT
PUBLIC_URL=${PUBLIC_URL:-https://tn-workshop.fewbytes.com}
GRAFANA_ADMIN_PASSWORD=$(r 16)
ELASTIC_PASSWORD=$(r 16)
WORKSHOP_ES_PASSWORD=$w
ES_READER_BASIC=$(printf 'workshop:%s' "$w" | base64 | tr -d '\n')
KIBANA_ENCRYPTION_KEY=$(r 24)
WORKSHOP_ANCHOR=${WORKSHOP_ANCHOR:-2026-12-20}
WORKSHOP_SEED=${WORKSHOP_SEED:-1}
EOT
echo "wrote .env"
