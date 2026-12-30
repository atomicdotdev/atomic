"""Native review-readiness -> insert original records -> retire Draft, without Git."""
import re
import sys

from native_support import ROOT, call, check, data, files_under, record, view


def history(name):
    return data('log', '--view', name, '--all', '--format', 'json')


def new_intent(title):
    before = {row['id'] for row in data('intent', 'list', '--json')}
    call('intent', 'new', title)
    row = next(row for row in data('intent', 'list', '--json') if row['id'] not in before)
    for path in (ROOT / '.vault/intents').glob('*/intent.md'):
        text = path.read_text()
        if re.search(r'^id: ' + re.escape(row['id']) + r'$', text, re.M):
            uid = re.search(r'^uid: (.+)$', text, re.M).group(1)
            return row['id'], uid
    raise AssertionError('created intent has no materialized identity')


def work_body(uid, complete):
    criterion = 'status=met verifiedBy="native-fixture" evidence="Exact fixture bytes checked before attestation"' if complete else 'status=unmet'
    status = 'done' if complete else 'open'
    return f''':::why
Preserve the two original native records during promotion.
:::
:::acceptance-criterion{{#{uid}-ac-1 {criterion}}}
The two source files have the expected fixture bytes.
:::
:::task{{#{uid}-1 status={status} criteria={uid}-ac-1}}
Implement the two fixture files.
::file-ref{{path=src/one.rs}}
::file-ref{{path=src/two.rs}}
:::
:::scope-in
src/one.rs and src/two.rs.
:::
:::scope-out
Git imports, remotes and production user data.
:::
:::constraint
Original change hashes and bytes must survive promotion.
:::
'''


def judge_cards(review):
    """Fill every generated criterion card with an evidenced `met` judgment."""
    path = next(path for path in (ROOT / '.vault/intents').glob('*/intent.md') if '::review-card{' in path.read_text())
    lines = []
    for line in path.read_text().split('---', 2)[2].splitlines():
        if line.startswith('::review-card{'):
            line = line.replace('outcome=pending', 'outcome=met rationale="Both original records and expected file bytes inspected" evidence="recorded src/one.rs and src/two.rs"')
        elif line.startswith(':::task{') and '-task-approval ' not in line and '-task-finding-' not in line:
            line = line.replace('status=open', 'status=done')
        lines.append(line)
    call('intent', 'update', review, '--body', '\n'.join(lines) + '\n', '--force')


def report():
    return data('review', '--from', 'agent', '--to', 'dev', '--json')['view_comparison']['conformance']


def added(conformance):
    return {row['hash'] for row in conformance['changes'] if row['direction'] == 'added_to_after'}


def unreviewed(conformance, key):
    return any(line.startswith(key + ':') and 'no applicable signed source-intent review' in line
               for line in conformance['diagnostics'])


def main():
    call('identity', 'new', 'native-author', '--set-default')
    call('identity', 'new', 'native-reviewer')
    call('init')
    check('native review fixture has no Git repository', not (ROOT / '.git').exists())
    call('view', 'create', 'agent', '--draft', '--parent', 'dev', '--switch')
    # The reviewed source intent must be assigned to the Draft being promoted.
    work_id, work_uid = new_intent('Native originals fixture')
    work = 'urn:atomic:intent:' + work_uid
    call('intent', 'update', work_id, '--body', work_body(work_uid, False), '--force')
    call('intent', 'attest', work_id, '--identity', 'native-author')
    (ROOT / 'src').mkdir()
    (ROOT / 'src/one.rs').write_bytes(b'fn one() {}\n')
    call('add', 'src/one.rs')
    record('original one')
    first = history('agent')[0]['hash']
    (ROOT / 'src/one.rs').write_bytes(b'fn one() { two(); }\n')
    (ROOT / 'src/two.rs').write_bytes(b'fn two() {}\n')
    call('add', 'src/two.rs')
    record('original two depends on one')
    second = history('agent')[0]['hash']
    check('two distinct original code identities recorded', first != second)
    original = data('change', second, '--format', 'json')
    check('second original retains dependency on first', first in original['dependencies'])
    before_review = report()
    check('unmet and unreviewed work is blocked in triage',
          before_review['approved_reviews'] == {work: []} and unreviewed(before_review, work_id))
    check('triage names both original records', {first, second} <= added(before_review))
    check('a review cannot be opened before the work is handed off',
          call('review', 'publish', '--source', work_id, '--dry-run', '--json', success=False).returncode != 0)

    check('work bytes satisfy the fixture before completion',
          (ROOT / 'src/one.rs').read_bytes() == b'fn one() { two(); }\n' and
          (ROOT / 'src/two.rs').read_bytes() == b'fn two() {}\n')
    call('intent', 'update', work_id, '--body', work_body(work_uid, True), '--force')
    call('intent', 'update', work_id, '--status', 'needs-review')
    call('intent', 'attest', work_id, '--identity', 'native-author')
    author = re.search(r'author:\s+(\S+)', call('intent', 'verify', work_id, '--identity', 'native-author').stdout.decode()).group(1)
    call('add', '.vault')
    record('hand the attested work off for review')
    review_id = data('review', 'publish', '--source', work_id, '--json')['review']['intent']
    opened = report()
    check('prepared but unapproved review does not satisfy readiness',
          opened['approved_reviews'] == {work: []} and unreviewed(opened, work_id))
    check('pending criterion judgments cannot be approved',
          call('review', 'publish', review_id, '--approve', '--identity', 'native-reviewer', '--json', success=False).returncode != 0)
    judge_cards(review_id)
    approval = data('review', 'publish', review_id, '--approve', '--identity', 'native-reviewer', '--json')
    check('approval is signed by the reviewer identity, not the work author',
          approval['status'] == 'approved' and approval['result']['approved_by'] != author)
    call('add', '.vault')
    record('retain signed work and review evidence')
    ready = report()
    check('independently reviewed work is ready for native insertion',
          ready['approved_reviews'] == {work: [approval['result']['approval']]})
    check('independent review clears the review finding', not unreviewed(ready, work_id))
    check('review report retains both original code identities', {first, second} <= added(ready))
    source_history = history('agent')
    target_before_preview = history('dev')
    source_hashes = {row['hash'] for row in source_history}
    # Pin both histories immediately before preview; code originals must
    # still be absent from the target until explicit insertion.
    baseline_hashes = {row['hash'] for row in target_before_preview}
    check('code originals remain Draft-only before insertion', not ({first, second} & baseline_hashes))
    candidate_hashes = source_hashes - baseline_hashes
    object_bytes = {str(path): path.read_bytes() for path in (ROOT / '.atomic/changes').rglob('*.change')}
    before_files = files_under(ROOT)
    before_ops = data('op', 'log', '--json')
    preview = call('insert', 'from-view', 'agent', '--to-view', 'dev', '--dry-run')
    check('native preview names the two originals', all(h[:8] in preview.stdout.decode() for h in (first, second)))
    check('preview preserves target history', history('dev') == target_before_preview)
    check('preview preserves source history', history('agent') == source_history)
    check('preview preserves working bytes', files_under(ROOT) == before_files)
    check('preview appends no working-copy operation', data('op', 'log', '--json') == before_ops)
    call('insert', 'from-view', 'agent', '--to-view', 'dev')
    check('promotion leaves current Draft selected', view() == 'agent')
    check('promotion preserves source history', history('agent') == source_history)
    promoted = history('dev')
    check('target references exactly the originals and evidence, no surrogate change', {r['hash'] for r in promoted} == baseline_hashes | candidate_hashes)
    check('both original code records now belong to Shared view', {first, second} <= {r['hash'] for r in promoted})
    check('promotion preserves all immutable change bytes', {str(p): p.read_bytes() for p in (ROOT / '.atomic/changes').rglob('*.change')} == object_bytes)
    call('insert', 'from-view', 'agent', '--to-view', 'dev')
    check('repeat insertion is membership-idempotent', history('dev') == promoted)
    call('view', 'switch', 'dev', '--force')
    check('Shared view materializes exact original result',
          (ROOT / 'src/one.rs').read_bytes() == b'fn one() { two(); }\n' and
          (ROOT / 'src/two.rs').read_bytes() == b'fn two() {}\n')
    call('view', 'delete', 'agent', '--force')
    check('landed Draft can be retired', not any(row['name'] == 'agent' for row in data('view', 'list', '--all', '--json')['views']))
    check('retiring Draft preserves Shared history', history('dev') == promoted)
    check('original change remains inspectable after Draft retirement', data('change', second, '--format', 'json')['hash'] == second)
    check('Shared working copy remains clean after Draft retirement', not call('status', '--short', '--no-untracked').stdout.strip())
    call('intent', 'verify', review_id, '--identity', 'native-reviewer')
    check('signed independent review survives Draft retirement', True)


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        import traceback
        traceback.print_exc()
        print('FAIL\t' + str(error), flush=True)
        sys.exit(1)
