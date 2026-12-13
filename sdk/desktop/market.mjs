#!/usr/bin/env node
// Assemble a Git marketplace from trusted pack.mjs receipts. No Git operations.
import {copyFileSync, mkdirSync, readFileSync, renameSync, rmSync, mkdtempSync, writeFileSync, existsSync} from 'node:fs';
import {createHash} from 'node:crypto';
import {join, resolve, dirname} from 'node:path';

const [output, ...receipts] = process.argv.slice(2);
if (!receipts.length) throw new Error('usage: node market.mjs <new-directory> <receipt.json> ...');
const dest = resolve(output);
if (existsSync(dest)) throw new Error('market directory already exists');
const stage = mkdtempSync(join(dirname(dest), '.market-'));
try {
  mkdirSync(join(stage, '.peregrine-plugin'));
  mkdirSync(join(stage, 'packages'));
  const ids = new Set();
  const plugins = receipts.map(file => {
    const {id, version, desktop, archive, sha256, description} = JSON.parse(readFileSync(file, 'utf8'));
    if (typeof id !== 'string' || !/^[a-z][a-z0-9_-]*(?:\.[a-z0-9_-]+)+$/.test(id)
        || ids.has(id) || typeof version !== 'string' || !/^\d+\.\d+\.\d+(?:[-+][a-zA-Z0-9.+-]+)?$/.test(version)
        || typeof desktop !== 'string' || !/^[0-9a-f]{64}$/.test(desktop))
      throw new Error('invalid or duplicate receipt');
    ids.add(id);
    const path = 'packages/' + id + '.peregrine';
    copyFileSync(archive, join(stage, path));
    const digest = createHash('sha256').update(readFileSync(join(stage, path))).digest('hex');
    if (digest !== sha256) throw new Error('archive digest mismatch');
    return {name:id, version, description:description ?? id, source:{source:'desktop', path, desktop}};
  });
  writeFileSync(join(stage, '.peregrine-plugin/marketplace.json'), JSON.stringify({plugins}, null, 2) + '\n');
  renameSync(stage, dest);
} catch (error) {
  rmSync(stage, {recursive:true, force:true});
  throw error;
}
