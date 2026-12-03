#!/usr/bin/env node

const fs = require('fs');
const path = require('path');

const root = path.resolve(__dirname, '..');
const packageVersion = require(path.join(root, 'package.json')).version;
const cargo = fs.readFileSync(path.join(root, 'Cargo.toml'), 'utf8');
const cargoVersion = cargo.match(/^version\s*=\s*"([^"]+)"/m)?.[1];

const versions = {
  'package.json': packageVersion,
  'Cargo.toml': cargoVersion
};
for (const [source, version] of Object.entries(versions)) {
  if (version !== packageVersion) {
    throw new Error(`Version mismatch: ${source} is ${version}, expected ${packageVersion}`);
  }
}

const refType = process.env.GITHUB_REF_TYPE;
const tag = refType === 'tag' ? process.env.GITHUB_REF_NAME : null;
if (refType === 'tag' && !tag) {
  throw new Error('GITHUB_REF_NAME is required for a tag-triggered release');
}
if (tag && tag !== `v${packageVersion}`) {
  throw new Error(`Release tag ${tag} does not match package version v${packageVersion}`);
}

console.log(`Version ${packageVersion} is synchronized.`);
