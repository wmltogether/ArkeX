// Check all dependency declarations. Cargo rejects cycles, but an acyclic edge can still
// cross a domain boundary. Use package names from metadata so renames cannot hide an edge.
import { execFileSync } from 'node:child_process';
import { resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const INTERNAL = {
  'arke-channel': [],
  'arke-formats': [],
  'arke-extension-api': [],
  'arkex-plugin-archiver': ['arke-core', 'arke-extension-api', 'arkex-plugin-archiver-metadata'],
  'arkex-plugin-archiver-metadata': ['arke-core', 'arke-extension-api', 'arke-lang'],
  'arke-notes': [],
  'arke-core': ['arke-channel', 'arke-formats'],
  'arke-lang': [],
  'arke-remote': ['arke-channel', 'arke-core'],
  'arke-ui': ['arke-core'],
  'arke-platform': ['arke-channel', 'arke-core', 'arke-remote', 'arke-lang'],
  'arke-indexd': ['arke-channel', 'arke-core'],
  'arke-video': ['arke-channel'],
  'arke-video-host': ['arke-video'],
  'arke-app': ['arke-channel', 'arke-lang', 'arke-core', 'arke-extension-api', 'arkex-plugin-archiver-metadata', 'arke-notes', 'arke-platform', 'arke-remote', 'arke-ui', 'arke-indexd', 'arke-video'],
  genfiles: [],
  genicon: [],
  xtask: ['arke-notes', 'arke-lang'],
};

const NATIVE_SDK = /^(?:windows|windows-core|windows-sys|windows-collections|winreg|objc2(?:-.+)?|block2|dispatch2|core-foundation(?:-sys)?|core-graphics(?:-types)?)$/;

/** Violations of the declared workspace dependency boundaries. */
export function architectureProblems(metadata) {
  const members = new Set(metadata.workspace_members);
  const packages = metadata.packages.filter((pkg) => members.has(pkg.id));
  const names = new Set(packages.map((pkg) => pkg.name));
  const problems = [];
  for (const pkg of packages) {
    if (!Object.hasOwn(INTERNAL, pkg.name)) {
      problems.push(`${pkg.name}: declare its dependency boundary in tools/check-architecture.mjs`);
      continue;
    }
    for (const dep of pkg.dependencies) {
      const edge = `${pkg.name} -> ${dep.name} (${dep.kind ?? 'normal'}, ${dep.target ?? 'all targets'})`;
      if (names.has(dep.name) && !INTERNAL[pkg.name].includes(dep.name)) {
        problems.push(`${edge}: forbidden internal dependency`);
      }
      if (/^gpui(?:[-_]|$)/.test(dep.name) && !['arke-app', 'arke-ui'].includes(pkg.name)) {
        problems.push(`${edge}: GPUI belongs in arke-app or arke-ui`);
      }
      if (NATIVE_SDK.test(dep.name) && dep.target == null) {
        problems.push(`${edge}: native SDK dependencies belong in target dependency tables`);
      }
    }
  }
  return problems;
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  try {
    const metadata = JSON.parse(execFileSync('cargo', [
      'metadata', '--no-deps', '--locked', '--offline', '--format-version', '1',
    ], {
      cwd: fileURLToPath(new URL('../', import.meta.url)),
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'inherit'],
    }));
    const problems = architectureProblems(metadata);
    if (problems.length) {
      console.error(problems.join('\n'));
      process.exitCode = 1;
    } else {
      console.log('Workspace dependency boundaries passed.');
    }
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
