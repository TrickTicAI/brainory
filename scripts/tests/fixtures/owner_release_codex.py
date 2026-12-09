#!/usr/bin/env python3
"""Downstream provider stand-in, installed only inside EX-48's disposable VM."""
import json
import sys

sys.dont_write_bytecode = True
import settings_fake_providers as fixture

original = fixture.answer


def answer(schema, evidence):
    result = original(schema, evidence)
    candidates = {row['id']: row for row in evidence.get('candidates', [])}
    for row in result.get('results', []):
        # Approve only this test's one invented statement, never arbitrary input.
        candidate = json.dumps(candidates.get(row['id'], {}))
        if 'MEM48 rehearsal: this project uses a blue ceramic teapot.' in candidate:
            row.update(score=0.95, reason='The invented rehearsal source establishes this preference.')
            if 'approved' in row:
                row['approved'] = True
    return result


fixture.answer = answer
if __name__ == '__main__':
    raise SystemExit(fixture.codex(sys.argv[1:]))
