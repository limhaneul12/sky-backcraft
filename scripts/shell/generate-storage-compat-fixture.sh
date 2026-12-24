#!/bin/sh
# Generate a storage compatibility fixture: a database created, migrated and
# populated by the storage code of this checkout, gzip-compressed. The
# compatibility pins open the committed fixture with the current code and
# require zero migrations applied and every row unchanged.
#
# Never regenerate the committed fixture: it is the "older database" case.
# When a migration is added, add a test that this fixture upgrades through it
# and reads back. To add a newer fixture beside it, pass its path:
#   generate-storage-compat-fixture.sh path/to/newer-fixture.sqlite.gz
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
committed="$root/crates/backcraft-storage/src/storage/migrations/compatibility-fixture.sqlite.gz"
fixture=${1:?usage: generate-storage-compat-fixture.sh NEW-FIXTURE-PATH}
fixture=$(CDPATH= cd -- "$(dirname -- "$fixture")" && pwd)/$(basename -- "$fixture")
if [ "$fixture" = "$committed" ]; then
	echo "refusing to overwrite the committed compatibility fixture" >&2
	exit 2
fi

cd "$root"
SKY_BACKCRAFT_STORAGE_COMPAT_FIXTURE="$fixture" \
	cargo test -p backcraft-storage --lib -- --ignored --exact \
	storage::live::automation_store::account_flow_tests::generate_storage_compatibility_fixture
ls -l "$fixture"
