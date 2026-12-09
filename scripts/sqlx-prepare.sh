#!/usr/bin/env bash
# Regenerates the maker's sqlx offline query data (crates/maker/.sqlx) after a query or migration
# changed: builds a scratch SQLite database from crates/maker/migrations and has sqlx's macros
# describe every query against it. Needs the sqlite3 CLI; commit the result.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
for m in "$root"/crates/maker/migrations/*.sql; do
  sqlite3 "$tmp/prepare.sqlite" < "$m"
done
rm -rf "$root/crates/maker/.sqlx"
mkdir -p "$root/crates/maker/.sqlx"
# A clean build of the crate, so every query! macro runs and writes its file.
DATABASE_URL="sqlite://$tmp/prepare.sqlite" SQLX_OFFLINE=false \
  SQLX_OFFLINE_DIR="$root/crates/maker/.sqlx" CARGO_TARGET_DIR="$tmp/target" \
  cargo check --manifest-path "$root/Cargo.toml" -p striker-maker --all-targets --quiet
ls "$root/crates/maker/.sqlx"
