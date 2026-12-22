#!/usr/bin/env bash
# Proves that every migration in migrations/ can be rolled back to the state
# the previous binary expects: the schema of a database migrated only up to
# the migration before it, and no _sqlx_migrations row for the migration.
#
#   DATABASE_URL=postgres://postgres:test@localhost:5432/postgres tests/check-rollbacks.sh
#   DATABASE_URL=... tests/check-rollbacks.sh --previous <git ref>
#
# DATABASE_URL must name a disposable PostgreSQL server: the script drops and
# creates the databases hoot_rollback_plain, hoot_rollback_sqlx and
# hoot_rollback_previous there, and leaves them in place when a check fails.
# It needs psql, pg_dump and a hoot binary (HOOT_BIN, or target/debug/hoot,
# built with cargo when missing).
#
# Without arguments, for every migration from the newest to the oldest:
#   1. In a database loaded with psql (no _sqlx_migrations table, like the
#      fixtures in ci.yml): the rollback restores the schema of the previous
#      migration, the migration applies again, and the rollback runs again.
#   2. In a database migrated with `hoot migrate`: the rollback removes exactly
#      its own _sqlx_migrations row, leaves every other row unchanged and
#      restores the schema of the previous migration.
# Schemas are compared as complete `pg_dump --schema-only` output, except that
# columns may come back in another order, since ADD COLUMN appends. The check
# runs against empty tables, so it does not prove that a rollback restores or
# keeps data; each script states what it discards.
#
# With --previous <git ref> (the commit a change starts from): when that commit
# lacks migrations this tree has, builds its hoot binary in a temporary git
# worktree (or takes HOOT_PREVIOUS_BIN), migrates a database with the current
# binary, rolls back the added migrations, and starts the previous binary far
# enough to pass its startup migration check.
set -euo pipefail

cd "$(dirname "$0")/.."

previous=""
while [ $# -gt 0 ]; do
    case "$1" in
    --previous)
        previous="${2:?--previous needs a git ref}"
        shift 2
        ;;
    *)
        echo "usage: tests/check-rollbacks.sh [--previous <git ref>]" >&2
        exit 2
        ;;
    esac
done

: "${DATABASE_URL:?Set DATABASE_URL to a disposable PostgreSQL server}"
server="${DATABASE_URL%/*}"
PG_DUMP="${PG_DUMP:-pg_dump}"
work="$(mktemp -d)"
base_tree=""
cleanup() {
    if [ -n "$base_tree" ]; then
        git worktree remove --force "$base_tree" >/dev/null 2>&1 || true
    fi
    rm -rf "$work"
}
trap cleanup EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

sql() { # database, psql arguments
    local database="$1"
    shift
    psql "$server/$database" -X -q -v ON_ERROR_STOP=1 "$@"
}

fresh() { # database
    PGOPTIONS="-c client_min_messages=warning" psql "$DATABASE_URL" -X -q -v ON_ERROR_STOP=1 \
        -c "DROP DATABASE IF EXISTS $1" -c "CREATE DATABASE $1"
}

discard() { # databases
    local database
    for database in "$@"; do
        psql "$DATABASE_URL" -X -q -v ON_ERROR_STOP=1 -c "DROP DATABASE IF EXISTS $database"
    done
}

# The whole schema as pg_dump writes it, including privileges. The only lines
# removed are the \restrict and \unrestrict lines, which carry a random token.
# The migration table is compared row by row instead.
schema() { # database, output file
    "$PG_DUMP" "$server/$1" --schema-only --no-owner --exclude-table=_sqlx_migrations |
        sed -e '/^\\restrict /d' -e '/^\\unrestrict /d' >"$2"
}

# Sorts the lines inside each CREATE TABLE. ADD COLUMN always appends, so a
# rollback that restores a dropped column puts it last in its table. Names,
# types, defaults and constraints are still compared.
by_column_name() { # dump
    awk '
        /^CREATE TABLE .*\($/ { print; body = 1; n = 0; next }
        body && /^\)/ {
            for (i = 1; i <= n; i++) print line[i] | "LC_ALL=C sort"
            close("LC_ALL=C sort"); print; body = 0; next
        }
        body { sub(/,$/, ""); line[++n] = $0; next }
        { print }
        { fflush() }
    ' "$1"
}

same_schema() { # database, expected dump, description
    schema "$1" "$work/actual.sql"
    if ! diff -u --label "expected" --label "actual" "$2" "$work/actual.sql" >"$work/schema.diff"; then
        by_column_name "$2" >"$work/expected.sorted"
        by_column_name "$work/actual.sql" >"$work/actual.sorted"
        if cmp -s "$work/expected.sorted" "$work/actual.sorted"; then
            return
        fi
        cat "$work/schema.diff" >&2
        fail "$3"
    fi
}

version_of() { # migration file name -> sqlx version
    local name="${1##*/}"
    echo $((10#${name%%_*}))
}

build_hoot() {
    if [ -n "${HOOT_BIN:-}" ]; then
        return
    fi
    HOOT_BIN="${CARGO_TARGET_DIR:-target}/debug/hoot"
    if [ ! -x "$HOOT_BIN" ]; then
        cargo build --locked --bin hoot
    fi
}

migrate() { # hoot binary, database
    MIGRATION_DATABASE_URL="$server/$2" "$1" migrate >"$work/migrate.log" 2>&1 ||
        { cat "$work/migrate.log" >&2; fail "$1 migrate failed on $2"; }
}

mapfile -t migrations < <(printf '%s\n' migrations/*.sql | sort)
[ "${#migrations[@]}" -gt 0 ] || fail "no migrations found"

# Every migration has a rollback of the same name, and every other script in
# migrations/rollback belongs to an operator-applied file in
# migrations/optional, which sqlx never records.
check_files() {
    local file name missing=0
    for file in "${migrations[@]}"; do
        name="${file##*/}"
        if [ ! -f "migrations/rollback/$name" ]; then
            echo "missing migrations/rollback/$name" >&2
            missing=1
        fi
    done
    for file in migrations/rollback/*; do
        name="${file##*/}"
        if [ -f "migrations/$name" ]; then
            continue
        fi
        if [ -f "migrations/optional/$name" ]; then
            if grep -q "_sqlx_migrations" "$file"; then
                echo "$file: optional DDL has no migration record to remove" >&2
                missing=1
            fi
            continue
        fi
        echo "$file has no migration" >&2
        missing=1
    done
    # Scripts leave the transaction to psql -1, so that several of them can
    # run in one transaction and a failure in any of them changes nothing.
    if grep -EHn '^[[:space:]]*(BEGIN|COMMIT|ROLLBACK|END)[[:space:]]*;' migrations/rollback/*.sql >&2; then
        echo "the lines above end or open a transaction; run the scripts with psql -1 instead" >&2
        missing=1
    fi
    [ "$missing" -eq 0 ] || fail "rollback scripts and migrations do not match"
}

# Rolls back migrations in one transaction, in the order given, as the
# installation guide describes.
rollback() { # database, migration files
    local database="$1" file
    local -a args=()
    shift
    for file in "$@"; do
        args+=(-f "migrations/rollback/${file##*/}")
    done
    sql "$database" -1 "${args[@]}" >"$work/rollback.log" 2>&1 ||
        { cat "$work/rollback.log" >&2; fail "rollback of ${*##*/} failed in $database"; }
}

records() { # database
    sql "$1" -At -c "SELECT version, description, installed_on, success, encode(checksum,'hex'), execution_time FROM _sqlx_migrations ORDER BY version"
}

# How far a binary gets at startup against a database.
#
# `hoot plugins` runs the same startup as `hoot serve` up to and including the
# migration check, then reads a registry change from stdin. With an empty
# stdin it stops with "invalid_json" without writing anything or contacting
# Slack, so that message means the check passed. The check itself reports
# "Migration mismatch". Not covered: `hoot serve` beyond the migration check
# (Slack verification, the embedded plugin upgrade check, the listeners).
start() { # hoot binary, database -> the binary's last "hoot: ..." line
    env -i PATH="$PATH" \
        DATABASE_URL="$server/$2" \
        SLACK_INSTALLATION_GENERATION=1 \
        HOOT_ENCRYPTION_KEY="AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" \
        HOOT_ENCRYPTION_KEY_ID=rollback-check \
        HOOT_PUBLIC_URL=https://hoot.invalid \
        SLACK_TEAM_ID=T0ROLLBACK SLACK_APP_ID=A0ROLLBACK SLACK_BOT_USER_ID=U0ROLLBACK \
        SLACK_TRANSPORT=http SLACK_SIGNING_SECRET=unused SLACK_BOT_TOKEN=unused \
        SLACK_OIDC_CLIENT_ID=unused SLACK_OIDC_CLIENT_SECRET=unused \
        "$1" plugins </dev/null >"$work/start.log" 2>&1 || true
    grep '^hoot: ' "$work/start.log" | tail -n 1 || true
}

passes_migration_check() { # hoot binary, database, description
    local outcome
    outcome="$(start "$1" "$2")"
    if [ "$outcome" != "hoot: invalid_json" ]; then
        cat "$work/start.log" >&2
        fail "$3 did not pass its migration check"
    fi
}

refuses_schema() { # hoot binary, database, description
    local outcome
    outcome="$(start "$1" "$2")"
    case "$outcome" in
    "hoot: Migration mismatch."*) ;;
    *)
        cat "$work/start.log" >&2
        fail "$3 should refuse this schema with a migration mismatch"
        ;;
    esac
}

check_all() {
    local plain=hoot_rollback_plain sqlx=hoot_rollback_sqlx
    local file version before i total="${#migrations[@]}"
    local -a after

    # Reference schemas: the same files, one at a time, each in a transaction
    # as sqlx applies them. after[i] is the schema once migrations[i] ran.
    fresh "$plain"
    schema "$plain" "$work/empty.sql"
    for i in "${!migrations[@]}"; do
        file="${migrations[$i]}"
        sql "$plain" -1 -f "$file" >"$work/apply.log" 2>&1 ||
            { cat "$work/apply.log" >&2; fail "$file does not apply"; }
        after[i]="$work/after-$(version_of "$file").sql"
        schema "$plain" "${after[$i]}"
    done

    # 1. Without a migration table.
    for ((i = total - 1; i >= 0; i--)); do
        file="${migrations[$i]}"
        before="$work/empty.sql"
        [ "$i" -eq 0 ] || before="${after[$((i - 1))]}"
        rollback "$plain" "$file"
        same_schema "$plain" "$before" \
            "rollback of ${file##*/} does not restore the schema of the previous migration"
        sql "$plain" -1 -f "$file" >"$work/apply.log" 2>&1 ||
            { cat "$work/apply.log" >&2; fail "$file does not apply again after its rollback"; }
        same_schema "$plain" "${after[$i]}" \
            "${file##*/} applied after its rollback differs from the first run"
        rollback "$plain" "$file"
    done
    same_schema "$plain" "$work/empty.sql" "rollbacks do not leave an empty schema"

    # 2. With the migration table that hoot migrate maintains.
    build_hoot
    fresh "$sqlx"
    migrate "$HOOT_BIN" "$sqlx"
    same_schema "$sqlx" "${after[$((total - 1))]}" \
        "hoot migrate and the migration files produce different schemas"
    [ "$(records "$sqlx" | wc -l)" -eq "$total" ] ||
        fail "hoot migrate recorded a different number of migrations than migrations/ holds"
    for ((i = total - 1; i >= 0; i--)); do
        file="${migrations[$i]}"
        version="$(version_of "$file")"
        before="$work/empty.sql"
        [ "$i" -eq 0 ] || before="${after[$((i - 1))]}"
        records "$sqlx" >"$work/records-before"
        grep -q "^$version|" "$work/records-before" ||
            fail "no migration record for ${file##*/} before its rollback"
        rollback "$sqlx" "$file"
        records "$sqlx" >"$work/records-after"
        grep -v "^$version|" "$work/records-before" >"$work/records-expected" || true
        diff -u --label "expected" --label "actual" "$work/records-expected" "$work/records-after" >&2 ||
            fail "rollback of ${file##*/} must remove its own migration record and no other"
        same_schema "$sqlx" "$before" \
            "rollback of ${file##*/} does not restore the schema of the previous migration"
        if [ "$i" -eq $((total - 1)) ]; then
            refuses_schema "$HOOT_BIN" "$sqlx" "the current binary, one migration behind,"
        fi
    done
    # An emptied database migrates again to the same schema and starts.
    migrate "$HOOT_BIN" "$sqlx"
    same_schema "$sqlx" "${after[$((total - 1))]}" "migrating again after all rollbacks differs"
    passes_migration_check "$HOOT_BIN" "$sqlx" "the current binary on a freshly migrated database"
    discard "$plain" "$sqlx"
    echo "OK: $total migrations roll back to the previous schema and remove their migration record."
}

check_previous() {
    local ref="$1" database=hoot_rollback_previous
    local commit file name i
    local -a added=()
    commit="$(git rev-parse --verify "$ref^{commit}")" || fail "unknown git ref $ref"

    # Migrations the previous commit has must be unchanged here: its binary
    # compares every checksum, and no rollback can repair an edited file.
    while read -r name; do
        case "$name" in migrations/*.sql) ;; *) continue ;; esac
        git diff --quiet "$commit" -- "$name" 2>/dev/null && [ -f "$name" ] ||
            fail "$name changed or disappeared since $ref; the previous binary cannot start on this schema"
    done < <(git ls-tree --name-only "$commit" migrations/)
    for file in "${migrations[@]}"; do
        git cat-file -e "$commit:$file" 2>/dev/null || added+=("$file")
    done
    if [ "${#added[@]}" -eq 0 ]; then
        echo "OK: no migration added since $ref; the previous binary needs no rollback."
        return
    fi
    echo "Migrations added since $ref: ${added[*]##*/}"

    build_hoot
    if [ -z "${HOOT_PREVIOUS_BIN:-}" ]; then
        base_tree="$work/previous"
        git worktree add --detach "$base_tree" "$commit" >/dev/null
        (
            cd "$base_tree"
            npm ci --prefix packages/sdk --ignore-scripts --no-audit --no-fund
            npm ci --prefix ui --ignore-scripts --no-audit --no-fund
            CARGO_TARGET_DIR="${HOOT_PREVIOUS_TARGET_DIR:-$PWD/target}" cargo build --locked --bin hoot
        )
        HOOT_PREVIOUS_BIN="${HOOT_PREVIOUS_TARGET_DIR:-$base_tree/target}/debug/hoot"
    fi

    fresh "$database"
    migrate "$HOOT_BIN" "$database"
    refuses_schema "$HOOT_PREVIOUS_BIN" "$database" "before any rollback, the previous binary"
    local -a newest_first=()
    for ((i = ${#added[@]} - 1; i >= 0; i--)); do
        newest_first+=("${added[$i]}")
    done
    rollback "$database" "${newest_first[@]}"
    passes_migration_check "$HOOT_PREVIOUS_BIN" "$database" "after the rollbacks, the previous binary"
    refuses_schema "$HOOT_BIN" "$database" "after the rollbacks, the current binary"
    discard "$database"
    echo "OK: the binary built from $ref passes its migration check after rolling back ${#added[@]} migration(s)."
}

check_files
if [ -n "$previous" ]; then
    check_previous "$previous"
else
    check_all
fi
