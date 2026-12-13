#!/usr/bin/env node
// Publisher-side assembly only. No source checkout, build tool or private
// key is required on the machine that opens the resulting .peregrine file.
import {execFileSync} from 'node:child_process';
import {createPrivateKey, createPublicKey, createHash, sign} from 'node:crypto';
import {copyFileSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {dirname, join, resolve, sep} from 'node:path';
import {parseArgs} from 'node:util';

const {values: args} = parseArgs({options: Object.fromEntries(
  ['client', 'service', 'key', 'build', 'out'].map(k => [k, {type:'string'}]))});
if (!args.service || !args.key || !args.build || !args.client || !args.out?.endsWith('.peregrine'))
  throw new Error('usage: node pack.mjs --client <Peregrine.app> --service <service-folder> --build <module.json> --key <publisher.pem> --out <name.peregrine>');

const input = realpathSync(args.service);
const client = join(resolve(args.client), 'Contents/MacOS/peregrine');
const build = JSON.parse(readFileSync(args.build, 'utf8'));
const file = 'peregrine-plugin.json';
const image = 'native/desktop.dylib', proof = 'native/desktop.json';
const sha = data => createHash('sha256').update(data).digest('hex');
const number = n => { const b = Buffer.alloc(8); b.writeBigUInt64LE(BigInt(n)); return b; };
const stage = mkdtempSync(join(tmpdir(), 'peregrine-publish-'));
try {
  const publisher = createPrivateKey(readFileSync(args.key));
  if (publisher.asymmetricKeyType !== 'ed25519') throw new Error('Ed25519 release key required');
  const plist = JSON.parse(execFileSync('/usr/bin/plutil',
    ['-convert', 'json', '-o', '-', join(resolve(args.client), 'Contents/Info.plist')]));
  const publicKey = createPublicKey(publisher).export({format:'der',type:'spki'}).subarray(-32).toString('hex');
  if (plist.PeregrineDesktopPublisher !== publicKey || plist.PeregrineDesktopABI !== build.sdkSha256)
    throw new Error('Publisher or SDK does not match the target client. Use the matching release kit.');
  const manifest = JSON.parse(readFileSync(join(input, file), 'utf8'));
  const files = [...(manifest.files ?? [])];
  if (manifest.execution === 'worker') files.push(manifest.main);
  for (const name of new Set(files)) {
    if (typeof name !== 'string' || name.includes('\\') || name.split('/').some(part => !part || part.startsWith('.'))
        || [file, image, proof].includes(name) || realpathSync(join(input, name)) !== input + sep + name)
      throw new Error('Invalid or reserved package path ' + name);
    mkdirSync(dirname(join(stage, name)), {recursive:true});
    copyFileSync(join(input, name), join(stage, name));
  }
  mkdirSync(join(stage, 'native'), {recursive:true});
  const binary = readFileSync(build.module);
  if (sha(binary) !== build.sha256 || !/^[a-f0-9]{64}$/.test(build.sdkSha256)) throw new Error('Module build receipt mismatch');
  const library = join(stage, image);
  writeFileSync(library, binary, {flag:'wx'});
  const identity = process.env.PEREGRINE_CODESIGN_IDENTITY || '-';
  execFileSync('codesign', ['--force', '--sign', identity, ...(identity === '-' ? [] : ['--timestamp', '--options', 'runtime']), library]);
  execFileSync('codesign', ['--verify', '--strict', library]);
  manifest.files = [...(manifest.files ?? []), image, proof];
  writeFileSync(join(stage, file), JSON.stringify(manifest, null, 2)+'\n');
  const digest = createHash('sha256').update('peregrine.desktop.v1\0').update(Buffer.from(build.sdkSha256,'hex'));
  for (const name of [...new Set([...files, file, image])].map(n=>Buffer.from(n)).sort(Buffer.compare)) {
    const bytes = readFileSync(join(stage, name.toString()));
    digest.update(number(name.length)).update(name).update(number(bytes.length)).update(bytes);
  }
  const receipt = digest.digest();
  writeFileSync(join(stage, proof), JSON.stringify({sdk:build.sdkSha256,signature:sign(null, receipt, publisher).toString('hex')})+'\n');
  const result = execFileSync(client, ['--plugin-worker-dev','pack',stage,resolve(args.out)], {
    env: {PATH:'/usr/bin:/bin:/usr/sbin:/sbin', HOME:stage, PEREGRINE_DATA_DIR:join(stage,'profile'), PEREGRINE_NO_KEYCHAIN:'1'},
  });
  console.log(JSON.stringify({id:manifest.id,version:manifest.version,description:manifest.description,desktop:receipt.toString('hex'),
    archive:JSON.parse(result).archive,sha256:sha(readFileSync(args.out))}));
} finally {
  rmSync(stage,{recursive:true,force:true});
}
