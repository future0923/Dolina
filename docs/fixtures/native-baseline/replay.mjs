// Compare a trusted legacy runner with the frozen records. Never open a user's database.
import {strict as assert} from 'node:assert';
import {readFileSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

const {Runs} = await import(pathToFileURL(resolve(process.argv[2], 'dist/runs.mjs')));
const file = name => new URL(name, import.meta.url);
const sql = readFileSync(file('runs.sql'), 'utf8');
const cases = JSON.parse(readFileSync(file('requests.json'), 'utf8'));
for (const [index, {request, link, conversation}] of cases.entries()) {
  const out = file('report-' + index + '.json');
  // The old request body never carried the scheduler's identity. Recover it
  // from the frozen receipt, not from the service being tested or user input.
  const expected = JSON.parse(readFileSync(out, 'utf8'));
  const plan = expected.sourcePlan;
  assert.equal(expected.run.runId, link.run);
  assert.equal(expected.sourceConversation, conversation.id);
  const root = mkdtempSync(join(tmpdir(), 'pg-run-replay-'));
  let service;
  try {
    service = new Runs(root, join(root, 'data'));
    service.db.exec(sql);
    service.db.exec(readFileSync(file('project-' + index + '.sql'), 'utf8'));
    const start = (body, origin) => service.start(body, undefined, conversation.id, undefined, undefined, origin);
    const receipt = start(request, plan);
    assert.equal(receipt.deduplicated, true);
    assert.equal(receipt.runId, link.run);
    assert.throws(() => start({...request, environment:'different'}, plan), /REQUEST_CONFLICT/);
    assert.throws(() => start(request, 'another-plan'), /REQUEST_CONFLICT/);
    if (plan) {
      assert.throws(() => service.start(request), /REQUEST_CONFLICT/);
      assert.throws(() => service.start({...request, planId:plan, sourcePlan:plan}), /REQUEST_CONFLICT/);
    }
    const report = service.report(receipt.runId);
    const serialized = JSON.stringify(report, null, 2) + '\n';
    if (process.argv[3] === '--record') writeFileSync(out, serialized);
    else {
      // Preserve every frozen field. Both fixtures contain explicit price checks;
      // only the first iOS check failed.
      const current = {
        ...expected,
        run: {...expected.run, ...(plan ? {sourcePlan:plan} : {}),
          outcome:index === 0 ? 'assertion_failed' : 'passed'},
        verification: [
          {caseId:'ios-case', status:index === 0 ? 'unsuccessful' : 'assertion_recorded'},
          {caseId:'android-case', status:'assertion_recorded'},
        ],
      };
      assert.deepEqual(JSON.parse(serialized), current);
    }
    assert.equal(service.db.prepare('SELECT count(*) AS n FROM runs').get().n, 1);
    console.log('OK', link.project, receipt.runId, report.summary);
  } finally {
    service?.db.close();
    rmSync(root, {recursive:true, force:true});
  }
}
