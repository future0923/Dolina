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
          // The archived attempts predate worker manifests and data baselines.
          // Neither platform can contribute a verified code or build match.
          codeSummary:{matched:0,changed:0,unknown:2},
          baselines:{ios:{state:'unknown'},android:{state:'unknown'}},
          outcome:index === 0 ? 'assertion_failed' : 'passed', purpose:'regression', requiredChecks:[]},
        screenshots:{total:2,steps:2,cases:0,available:1+index,purged:1-index,reasons:{}},
        acceptance:{asserted:index===0?1:2,missing:0,missingChecks:[],unresolved:[],retried:0,
          missingProjects:[],byProject:{
            ios:{cases:1,missing:0,passed:index,asserted:index,required:0,missingChecks:[],invalidChecks:[]},
            android:{cases:1,missing:0,passed:1,asserted:1,required:0,missingChecks:[],invalidChecks:[]},
          },
          notRun:0,unverified:0,allVerified:index===1,fullRegression:false},
        verification: [
          {caseId:'ios-case', attempts:1, checks:1, status:index === 0 ? 'unsuccessful' : 'assertion_recorded'},
          {caseId:'android-case', attempts:1, checks:1, status:'assertion_recorded'},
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
