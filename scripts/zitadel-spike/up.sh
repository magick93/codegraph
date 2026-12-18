#!/usr/bin/env bash
# Start a throwaway Zitadel (+ Postgres) for the #1097 S0 spike.
# Usage: up.sh <out-dir>   (the admin PAT is written to <out-dir>/admin.pat)
# Tear down: docker rm -f zitadel zdb && docker network rm zspike
set -euo pipefail
OUT="$(realpath "${1:?usage: up.sh <out-dir>}")"
IMAGE="${ZITADEL_IMAGE:-ghcr.io/zitadel/zitadel:v4.22.1}"
mkdir -p "$OUT" && chmod 777 "$OUT"
docker network create zspike >/dev/null 2>&1 || true
docker run -d --name zdb --network zspike -e POSTGRES_PASSWORD=postgres postgres:16 >/dev/null
until docker exec zdb pg_isready -U postgres >/dev/null 2>&1; do sleep 1; done
docker run -d --name zitadel --network zspike -p 8080:8080 -v "$OUT":/out \
  -e ZITADEL_EXTERNALDOMAIN=localhost -e ZITADEL_EXTERNALPORT=8080 \
  -e ZITADEL_EXTERNALSECURE=false -e ZITADEL_TLS_ENABLED=false \
  -e ZITADEL_DATABASE_POSTGRES_HOST=zdb -e ZITADEL_DATABASE_POSTGRES_PORT=5432 \
  -e ZITADEL_DATABASE_POSTGRES_DATABASE=zitadel \
  -e ZITADEL_DATABASE_POSTGRES_USER_USERNAME=zitadel -e ZITADEL_DATABASE_POSTGRES_USER_PASSWORD=zitadel \
  -e ZITADEL_DATABASE_POSTGRES_USER_SSL_MODE=disable \
  -e ZITADEL_DATABASE_POSTGRES_ADMIN_USERNAME=postgres -e ZITADEL_DATABASE_POSTGRES_ADMIN_PASSWORD=postgres \
  -e ZITADEL_DATABASE_POSTGRES_ADMIN_SSL_MODE=disable \
  -e ZITADEL_FIRSTINSTANCE_ORG_NAME=acme \
  -e ZITADEL_FIRSTINSTANCE_ORG_MACHINE_MACHINE_USERNAME=admin-bot \
  -e ZITADEL_FIRSTINSTANCE_ORG_MACHINE_MACHINE_NAME=admin-bot \
  -e ZITADEL_FIRSTINSTANCE_ORG_MACHINE_PAT_EXPIRATIONDATE=2030-01-01T00:00:00Z \
  -e ZITADEL_FIRSTINSTANCE_PATPATH=/out/admin.pat \
  "$IMAGE" start-from-init --masterkey MasterkeyNeedsToHave32Characters --tlsMode disabled >/dev/null
for _ in $(seq 1 100); do curl -sf http://localhost:8080/debug/ready >/dev/null && break; sleep 3; done
curl -sf http://localhost:8080/debug/ready >/dev/null
until [ -s "$OUT/admin.pat" ]; do sleep 1; done
echo "zitadel ready; PAT at $OUT/admin.pat"
