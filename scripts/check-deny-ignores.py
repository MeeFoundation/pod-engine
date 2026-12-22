#!/usr/bin/env -S python3 -I
"""Refuses deny.toml's advisory ignores that are not one advisory by its id with a dated reason, or whose date has come.

Each entry reads `{ id = "RUSTSEC-…", reason = "until YYYY-MM-DD: why the ignore is admissible" }`; the date is
the first day, UTC, the entry no longer holds. cargo-deny admits no key beyond `id` and `reason`, so the date
lives in the reason. Practice: pod-docs/openspec/specs/code-practices/dependency-updates.md.
"""

import sys

# Before any other import: without -I a module file beside the script shadows the standard library.
if not sys.flags.isolated:
    sys.exit(f'{sys.argv[0]}: run in isolated mode, python3 -I')

import datetime
import re
import tomllib
from pathlib import Path

DENY = Path(__file__).resolve().parent.parent / 'deny.toml'
REASON = re.compile(r'^until (\d{4}-\d{2}-\d{2}): \S')


def main() -> int:
    with DENY.open('rb') as f:
        ignores = tomllib.load(f).get('advisories', {}).get('ignore', [])
    today = datetime.datetime.now(datetime.UTC).date()
    errors = []
    for entry in ignores:
        if isinstance(entry, str):
            errors.append(f'{entry}: a bare id carries no reason; write {{ id = "…", reason = "until …: …" }}')
            continue
        if not isinstance(entry, dict) or not isinstance(entry.get('id'), str):
            errors.append(f'{entry!r}: an ignore names one advisory by its id, not a crate')
            continue
        advisory = entry['id']
        match = REASON.match(entry.get('reason', ''))
        if match is None:
            errors.append(f'{advisory}: the reason opens with "until YYYY-MM-DD: " and says why the ignore is admissible')
            continue
        try:
            until = datetime.date.fromisoformat(match.group(1))
        except ValueError:
            errors.append(f'{advisory}: {match.group(1)} is no date')
            continue
        if today >= until:
            errors.append(f'{advisory}: ignored until {until}, today is {today}; take the fix or re-argue the ignore')
        else:
            print(f'deny.toml: {advisory} ignored until {until}')
    for error in errors:
        print(f'deny.toml: {error}', file=sys.stderr)
    return 1 if errors else 0


if __name__ == '__main__':
    sys.exit(main())
