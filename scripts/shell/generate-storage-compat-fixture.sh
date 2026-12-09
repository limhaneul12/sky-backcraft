#!/bin/sh
# Regenerate the storage compatibility fixture: a database created, migrated
# and populated by the storage code of this checkout, gzip-compressed. The
# compatibility pins open it with the current code and require zero migrations
# applied and every row unchanged. Regenerate only when a new migration is
# added on purpose, and update the pinned digests in the same change.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
fixture="$root/crates/backcraft-storage/src/storage/migrations/compatibility-fixture.sqlite.gz"

cd "$root"
SKY_BACKCRAFT_STORAGE_COMPAT_FIXTURE="$fixture" \
	cargo test -p backcraft-storage --lib -- --ignored --exact \
	storage::automation_store::account_flow_tests::generate_storage_compatibility_fixture
ls -l "$fixture"
