#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

CARGO_ARGS=()
if [ -n "${CARGO_MIRROR_URL:-}" ]; then
  CARGO_ARGS+=(--config 'source.crates-io.replace-with="custom-mirror"' --config "source.custom-mirror.registry=\"${CARGO_MIRROR_URL}\"")
fi

echo "==> [1/6] Ensuring local PostgreSQL 16 (pgvector), Redis, and MinIO are running"
docker compose up -d
for svc in postgres redis minio; do
  echo "    waiting for $svc health..."
  for _ in $(seq 1 30); do
    status="$(docker inspect -f '{{.State.Health.Status}}' "ai-workbench-${svc}-1" 2>/dev/null || echo "starting")"
    if [ "$status" = "healthy" ]; then
      break
    fi
    sleep 1
  done
  [ "$status" = "healthy" ] || { echo "ERROR: $svc is not healthy ($status)"; exit 1; }
done

echo "==> [2/6] Running PostgreSQL migrations + non-privileged app role check"
cargo run "${CARGO_ARGS[@]}" -p cloud-engine -- migrate

echo "==> [3/6] Running idempotent dev seed (1st pass)"
cargo run "${CARGO_ARGS[@]}" -p cloud-engine -- seed
echo "==> [3b/6] Re-running idempotent dev seed (2nd pass)"
cargo run "${CARGO_ARGS[@]}" -p cloud-engine -- seed

echo "==> [4/6] Writing smoke object to Docker MinIO private bucket"
cargo run "${CARGO_ARGS[@]}" -p cloud-engine -- smoke-storage --mode write-and-read

echo "==> [5/6] Recreating MinIO container (keeping minio-data named volume) and reading back"
docker compose up -d --force-recreate minio
for _ in $(seq 1 30); do
  status="$(docker inspect -f '{{.State.Health.Status}}' "ai-workbench-minio-1" 2>/dev/null || echo "starting")"
  if [ "$status" = "healthy" ]; then
    break
  fi
  sleep 1
done
[ "$status" = "healthy" ] || { echo "ERROR: minio did not become healthy after recreate"; exit 1; }
cargo run "${CARGO_ARGS[@]}" -p cloud-engine -- smoke-storage --mode read-only

echo "==> [6/6] Running unit & integration test suite (RLS + AC-01..AC-08)"
cargo test "${CARGO_ARGS[@]}" --workspace -- --test-threads=1

echo "==> P0-01 ~ P0-05 smoke & acceptance verification PASSED"
