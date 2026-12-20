#!/bin/sh
# One-shot: kibana_system password, and the read-only `workshop` user (built-in `viewer` role
# plus cluster `monitor`).
set -eu
ES=http://es:9200
A="elastic:${ELASTIC_PASSWORD}"
until curl -fsS -u "$A" "$ES/_cluster/health?wait_for_status=yellow&timeout=5s" >/dev/null; do sleep 3; done
curl -fsS -u "$A" -XPOST "$ES/_security/user/kibana_system/_password" -H 'content-type: application/json' \
  -d "{\"password\":\"${ELASTIC_PASSWORD}\"}" >/dev/null
# viewer has no cluster privileges; GET / (version) and _cat need `monitor`.
curl -fsS -u "$A" -XPUT "$ES/_security/role/workshop_monitor" -H 'content-type: application/json' \
  -d '{"cluster":["monitor"]}' >/dev/null
curl -fsS -u "$A" -XPUT "$ES/_security/user/workshop" -H 'content-type: application/json' \
  -d "{\"password\":\"${WORKSHOP_ES_PASSWORD}\",\"roles\":[\"viewer\",\"workshop_monitor\"],\"full_name\":\"workshop attendee (read-only)\"}" >/dev/null
echo "es-setup: done"
