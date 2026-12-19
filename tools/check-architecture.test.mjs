import assert from 'node:assert/strict';
import { test } from 'node:test';
import { architectureProblems } from './check-architecture.mjs';

function fixture(...entries) {
  const packages = entries.map(([name, dependencies = []]) => ({ id: name, name, dependencies }));
  return { packages, workspace_members: packages.map((pkg) => pkg.id) };
}

test('accepts the domain chain and UI-owned GPUI dependency', () => {
  assert.deepEqual(architectureProblems(fixture(
    ['arke-formats'],
    ['arke-core', [{ name: 'arke-formats' }]],
    ['arke-lang'],
    ['arke-remote', [{ name: 'arke-core' }]],
    ['arke-platform', [{ name: 'arke-core' }, { name: 'arke-remote' }, { name: 'arke-lang' }]],
    ['arke-ui', [{ name: 'arke-core' }, { name: 'gpui-pre', rename: 'gpui' }]],
  )), []);
});

test('rejects an acyclic reverse dependency that Cargo would permit', () => {
  const problems = architectureProblems(fixture(
    ['arke-core', [{ name: 'arke-remote' }]], ['arke-remote'],
  ));
  assert.equal(problems.length, 1);
  assert.match(problems[0], /arke-core -> arke-remote.*forbidden/);
});

test('does not hide forbidden edges behind dependency kinds, targets or renames', () => {
  for (const kind of [null, 'dev', 'build']) {
    const problems = architectureProblems(fixture(
      ['arke-platform', [{ name: 'arke-app', rename: 'app', kind, target: 'cfg(windows)', optional: true }]],
      ['arke-app'],
    ));
    assert.equal(problems.length, 1);
    assert.match(problems[0], /arke-platform -> arke-app.*cfg\(windows\).*forbidden/);
  }
});

test('rejects GPUI in a domain crate even when renamed or target-specific', () => {
  for (const name of ['gpui', 'gpui-pre', 'gpui-pre-windows', 'gpui_platform']) {
    const problems = architectureProblems(fixture(
      ['arke-platform', [{ name, rename: 'renderer', target: 'cfg(windows)' }]],
    ));
    assert.equal(problems.length, 1);
    assert.match(problems[0], /GPUI belongs/);
  }
});

test('extension metadata can verify locale coverage against the language registry without GPUI', () => {
  assert.deepEqual(architectureProblems(fixture(
    ['arke-lang'],
    ['arkex-plugin-archiver-metadata', [{ name: 'arke-lang', kind: 'dev' }]],
  )), []);
  const problems = architectureProblems(fixture(
    ['arkex-plugin-archiver-metadata', [{ name: 'gpui-pre', rename: 'gpui', kind: 'dev' }]],
  ));
  assert.equal(problems.length, 1);
  assert.match(problems[0], /GPUI belongs/);
});

test('new members require an explicit domain boundary', () => {
  assert.match(architectureProblems(fixture(['arke-new']))[0], /declare its dependency boundary/);
});

test('isolates the shared video protocol from application and OS services', () => {
  assert.deepEqual(architectureProblems(fixture(
    ['arke-video'],
    ['arke-video-host', [{ name: 'arke-video' }]],
    ['arke-app', [{ name: 'arke-video' }]],
  )), []);
  for (const name of ['arke-core', 'arke-platform', 'arke-app']) {
    const problems = architectureProblems(fixture(
      ['arke-video', [{ name }]], [name],
    ));
    assert.match(problems[0], /forbidden internal dependency/);
  }
});

test('ignores non-members and ordinary external dependencies', () => {
  const metadata = fixture(['arke-core', [{ name: 'serde' }]]);
  metadata.packages.push({ id: 'vendor', name: 'vendor', dependencies: [{ name: 'gpui-pre' }] });
  assert.deepEqual(architectureProblems(metadata), []);
});

test('rejects unconditional native SDK dependencies across kinds and aliases', () => {
  for (const name of ['windows', 'windows-core', 'objc2', 'objc2-foundation', 'block2', 'core-foundation', 'dispatch2']) {
    for (const kind of [null, 'dev', 'build']) {
      const problems = architectureProblems(fixture(
        ['arke-platform', [{ name, rename: 'native', kind, optional: true, target: null }]],
      ));
      assert.equal(problems.length, 1);
      assert.match(problems[0], /native SDK dependencies belong in target dependency tables/);
    }
  }
});

test('accepts native SDK declarations in conditional or explicit target tables', () => {
  assert.deepEqual(architectureProblems(fixture(
    ['arke-platform', [
      { name: 'windows', target: 'cfg(windows)' },
      { name: 'objc2', target: 'cfg(target_os = "macos")' },
      { name: 'block2', kind: 'dev', target: 'aarch64-apple-darwin' },
    ]],
  )), []);
});

test('keeps portable primitives and host binding generators unrestricted', () => {
  assert.deepEqual(architectureProblems(fixture(
    ['arke-platform', ['libc', 'windows-bindgen', 'serde'].map((name) => ({ name }))],
  )), []);
});
