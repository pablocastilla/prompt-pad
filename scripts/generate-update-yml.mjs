#!/usr/bin/env node
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

function usage() {
  console.error(
    'Usage: node scripts/generate-update-yml.mjs --version <v> --file <path> [--file <path> ...] [--url-name <name> ...] --out <path>'
  );
}

function parseArgs(argv) {
  let version = '';
  const files = [];
  const urlNames = [];
  let out = '';

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--help' || arg === '-h') {
      usage();
      process.exit(0);
    }

    const eqIdx = arg.indexOf('=');
    const flag = eqIdx >= 0 ? arg.slice(0, eqIdx) : arg;
    const nextValue = () => {
      if (eqIdx >= 0) return arg.slice(eqIdx + 1);
      if (i + 1 >= argv.length) {
        throw new Error(`Missing value for ${flag}`);
      }
      i += 1;
      return argv[i];
    };

    switch (flag) {
      case '--version':
        version = nextValue().trim().replace(/^v/i, '');
        break;
      case '--file':
        files.push(nextValue());
        break;
      case '--url-name':
        urlNames.push(nextValue());
        break;
      case '--out':
        out = nextValue();
        break;
      default:
        throw new Error(`Unknown argument: ${arg}`);
    }
  }

  if (!version) throw new Error('Missing required --version <v>');
  if (files.length === 0) throw new Error('Missing required --file <path>');
  if (!out) throw new Error('Missing required --out <path>');
  if (urlNames.length > files.length) {
    throw new Error('--url-name cannot be specified more times than --file');
  }

  return { version, files, urlNames, out };
}

function yamlScalar(value) {
  if (/^[A-Za-z0-9._+/=-]+$/.test(value)) {
    return value;
  }
  return `'${value.replace(/'/g, "''")}'`;
}

function hashFile(filePath) {
  return new Promise((resolve, reject) => {
    const hash = createHash('sha512');
    let size = 0;
    const stream = fs.createReadStream(filePath);
    stream.on('data', (chunk) => {
      size += chunk.length;
      hash.update(chunk);
    });
    stream.on('error', reject);
    stream.on('end', () => {
      resolve({
        sha512: hash.digest('base64'),
        size,
      });
    });
  });
}

async function main() {
  const { version, files, urlNames, out } = parseArgs(process.argv.slice(2));

  const entries = [];
  for (let i = 0; i < files.length; i++) {
    const filePath = files[i];
    const stat = fs.statSync(filePath);
    if (!stat.isFile()) {
      throw new Error(`Not a regular file: ${filePath}`);
    }
    const { sha512, size } = await hashFile(filePath);
    const url = urlNames[i] || path.basename(filePath);
    entries.push({ url, sha512, size });
  }

  const releaseDate = new Date().toISOString();
  const primary = entries[0];

  const lines = [
    `version: ${yamlScalar(version)}`,
    'files:',
    ...entries.flatMap((entry) => [
      `  - url: ${yamlScalar(entry.url)}`,
      `    sha512: ${entry.sha512}`,
      `    size: ${entry.size}`,
    ]),
    `path: ${yamlScalar(primary.url)}`,
    `sha512: ${primary.sha512}`,
    `releaseDate: '${releaseDate}'`,
    '',
  ];

  fs.mkdirSync(path.dirname(path.resolve(out)), { recursive: true });
  fs.writeFileSync(out, lines.join('\n'), 'utf8');
}

main().catch((err) => {
  console.error(err instanceof Error ? err.message : String(err));
  usage();
  process.exit(1);
});
