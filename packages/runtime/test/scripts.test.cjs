const assert = require('node:assert/strict');
const { mkdtempSync, mkdirSync, realpathSync, rmSync, symlinkSync, writeFileSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const { test } = require('node:test');
const { createRuntime } = require('..');
const { HANG_TIMEOUT, localProvider, unwrap, readRecord } = require('./fixtures.cjs');

for (const profile of ['coding', 'coding-no-sandbox']) {
  test(`packaged host executes ${profile} with explicit asset roots and isolated instructions`, { timeout: HANG_TIMEOUT }, async t => {
    const directory = mkdtempSync(join(tmpdir(), 'kraai-node-script-'));
    const storage = join(directory, 'storage');
    const workspace = join(directory, 'workspace');
    mkdirSync(storage);
    mkdirSync(workspace);
    writeFileSync(join(storage, 'AGENTS.md'), 'Use the storage-root-only instruction.');
    const provider = await localProvider(t, [
      { input: '# timeout=10min permissions=workspace-read\n42' },
      'Completed',
    ]);
    const runtime = createRuntime({ storage_root: storage });
    t.after(async () => {
      await runtime.shutdown();
      rmSync(directory, { recursive: true, force: true });
    });
    assert.deepEqual(unwrap(await runtime.waitForStartup()), { Ready: { protocol_version: 1 } });
    unwrap(await runtime.saveSettings(provider.settings));
    const session = unwrap(await runtime.createSessionWith({ workspace_dir: workspace, profile_id: profile }));
    const events = runtime.subscribe();
    unwrap(await runtime.sendMessage(session, 'Calculate', 'test-model', 'local', {}));
    let call;
    for (;;) {
      const read = await events.next();
      assert.equal(read.type, 'event');
      const event = read.value.event;
      if (typeof event !== 'object') continue;
      assert.ok(!('SessionError' in event) && !('StreamError' in event), JSON.stringify(event));
      if ('ItemStarted' in event && event.ItemStarted.item.type === 'script_call') call = event.ItemStarted.item;
      if ('ScriptResultReady' in event) {
        const history = unwrap(await runtime.getHistoryPage(session, null, 200)).messages;
        const result = Object.values(history).find(message => message.content.type === 'script_result');
        assert.equal(call.name, 'kraai_nushell');
        assert.equal(call.call_id, result.content.call_id);
        assert.equal(event.ScriptResultReady.outcome.status, 'completed', JSON.stringify(result));
        assert.equal(event.ScriptResultReady.outcome.exit_code, 0);
        assert.deepEqual(event.ScriptResultReady.outcome, result.content.outcome);
        assert.match(result.content.output.filter((part) => part.type === "text").map((part) => part.text).join("\n"), /42/);
        break;
      }
    }
    assert.ok(provider.requests[0].messages.some(message => typeof message.content === 'string' && message.content.includes('storage-root-only instruction')));
    events.close();
    unwrap(await runtime.shutdown());
  });
}

const fileContextCases = [false, true].flatMap(codex =>
  [false, true].map(symlinked => ({ codex, symlinked })));
for (const { codex, symlinked } of fileContextCases) {
  test(`opened files reach ${codex ? 'Codex' : 'Chat Completions'} HTTP requests after real commands${symlinked ? ' in a symlinked workspace' : ''}`, { timeout: HANG_TIMEOUT }, async t => {
    const directory = mkdtempSync(join(tmpdir(), 'kraai-file-context-'));
    const workspace = join(directory, 'workspace');
    mkdirSync(workspace);
    writeFileSync(join(workspace, 'sample.txt'), 'original\r\nsecond line\n');
    const sessionWorkspace = symlinked ? join(directory, 'workspace-link') : workspace;
    if (symlinked) symlinkSync(workspace, sessionWorkspace, process.platform === 'win32' ? 'junction' : 'dir');
    const script = source => ({ input: `# timeout=10min\n${source}` });
    const provider = await localProvider(t, [
      script('kraai-open-files sample.txt'),
      script('42'),
      script('kraai-edit-file sample.txt [{start_line: 1, end_line: 1, old_text: "original\\r\\n", new_text: "updated\\r\\n"}]'),
      script('kraai-close-files sample.txt'),
      script('kraai-open-files sample.txt'),
      'Finished probe',
    ], { codex });
    const runtime = createRuntime({ storage_root: join(directory, 'storage') });
    t.after(async () => {
      await runtime.shutdown();
      rmSync(directory, { recursive: true, force: true });
    });
    assert.deepEqual(unwrap(await runtime.waitForStartup()), { Ready: { protocol_version: 1 } });
    unwrap(await runtime.saveSettings(provider.settings));
    const session = unwrap(await runtime.createSessionWith({ workspace_dir: sessionWorkspace, profile_id: 'coding-no-sandbox' }));
    const events = runtime.subscribe();
    t.after(() => events.close());
    unwrap(await runtime.sendMessage(session, 'Exercise the opened files', 'test-model', 'local', {}));
    for (;;) {
      const read = await events.next();
      assert.equal(read.type, 'event');
      const event = read.value.event;
      if (typeof event !== 'object') continue;
      for (const name of ['SessionError', 'StreamError', 'ContinuationFailed']) {
        assert.ok(!(name in event), JSON.stringify(event));
      }
      if ('ScriptResultReady' in event) assert.equal(event.ScriptResultReady.outcome.status, 'completed');
      if ('StreamComplete' in event && provider.requests.length === 6) break;
    }
    const messages = provider.requests.map(request => request.input ?? request.messages);
    const text = message => typeof message.content === 'string' ? message.content
      : (message.content ?? []).map(part => part.text ?? '').join('');
    const files = request => request.filter(message => text(message).startsWith('Opened file:'));
    assert.equal(files(messages[0]).length, 0);
    assert.equal(files(messages[1]).length, 1);
    assert.match(text(files(messages[1])[0]), /1\|original\r\n2\|second line\n/);
    assert.deepEqual(messages[2].slice(0, messages[1].length), messages[1]);
    assert.equal(files(messages[3]).length, 1);
    assert.match(text(messages[3].at(-1)), /1\|updated\r\n2\|second line\n/);
    assert.ok(!text(files(messages[3])[0]).includes('1|original'));
    assert.equal(files(messages[4]).length, 0);
    assert.equal(files(messages[5]).length, 1);
    assert.match(text(messages[5].at(-1)), /1\|updated\r\n/);
    const history = unwrap(await runtime.getHistoryPage(session, null, 200)).messages;
    assert.ok(!Object.values(history).some(message => message.content.type === 'file_context'));
    unwrap(await runtime.shutdown());
    const context = readRecord(join(directory, 'storage'), 'context', session);
    const opens = context.events.flatMap(event => event.mutations)
      .filter(mutation => mutation.kind === 'open-file');
    assert.equal(opens.length, 2);
    for (const open of opens) {
      assert.equal(open.scope.kind, 'workspace');
      assert.equal(realpathSync.native(open.scope.root), realpathSync.native(workspace));
    }
  });
}
