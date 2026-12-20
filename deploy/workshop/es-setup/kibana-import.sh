#!/bin/sh
# Create kibana/saved-objects.ndjson's objects as the elastic user, one by one through the
# create API (Kibana has no login page: anonymous only). The create API takes the attributes as
# current-version, which _import without migration versions does not.
#   podman run --rm --network tn-workshop_default --env-file .env -v ./kibana:/k:ro,Z \
#     -v ./es-setup:/s:ro,Z docker.io/curlimages/curl:8.17.0 sh /s/kibana-import.sh
set -eu
K=http://kibana:5601/kibana
until curl -fsS -o /dev/null "$K/api/status"; do sleep 3; done
while IFS= read -r line; do
  type=$(printf '%s' "$line" | sed -n 's/^{"type": "\([^"]*\)", "id": "\([^"]*\)".*/\1/p')
  id=$(printf '%s' "$line" | sed -n 's/^{"type": "\([^"]*\)", "id": "\([^"]*\)".*/\2/p')
  body=$(printf '%s' "$line" | sed 's/^{"type": "[^"]*", "id": "[^"]*", //; s/^/{/')
  printf '%s %s: ' "$type" "$id"
  curl -fsS -u "elastic:${ELASTIC_PASSWORD}" -H 'kbn-xsrf: true' -H 'content-type: application/json' \
    -XPOST "$K/api/saved_objects/$type/$id?overwrite=true" -d "$body" -o /dev/null -w '%{http_code}\n'
done < /k/saved-objects.ndjson
