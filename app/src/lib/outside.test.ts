import assert from 'node:assert/strict';
import { test } from 'node:test';

import { commandLine, outsideSummary, secretNames, splitCommandLine, toolId, validServerName } from './outside';

test('a command line is split the way the user meant it', () => {
  assert.deepEqual(splitCommandLine('npx -y @modelcontextprotocol/server-filesystem C:\\Notes'), [
    'npx',
    '-y',
    '@modelcontextprotocol/server-filesystem',
    'C:\\Notes',
  ]);
  // Quotes group words, of either kind, and a path keeps its backslashes.
  assert.deepEqual(splitCommandLine('  "C:\\Program Files\\tool\\server.exe"  --root \'D:\\My Notes\'  '), [
    'C:\\Program Files\\tool\\server.exe',
    '--root',
    'D:\\My Notes',
  ]);
  assert.deepEqual(splitCommandLine('tool --name "" x'), ['tool', '--name', '', 'x']);
  assert.deepEqual(splitCommandLine('   '), []);

  const parts = ['C:\\Program Files\\tool\\server.exe', '--root', 'D:\\My Notes', ''];
  assert.deepEqual(splitCommandLine(commandLine({ command: parts[0], args: parts.slice(1) })), parts);
});

test('names are what the app accepts', () => {
  for (const good of ['notes2', 'my-wiki', 'a_b']) assert.equal(validServerName(good), true, good);
  for (const bad of ['', 'My Notes', 'a__b', 'x'.repeat(25), 'ü']) assert.equal(validServerName(bad), false, bad);
  assert.equal(toolId('notes2', 'search'), 'mcp__notes2__search');
  assert.equal(toolId('notes2', 'create page!'), 'mcp__notes2__create_page_');
  assert.equal(toolId('notes2', 'x'.repeat(100)).length, 64);
  assert.deepEqual(secretNames(' NOTION_TOKEN, API_KEY  NOTION_TOKEN '), ['NOTION_TOKEN', 'API_KEY']);
  assert.deepEqual(secretNames(''), []);
});

test('the outside tools a run called are summed up by tool', () => {
  assert.equal(
    outsideSummary(['mcp__notes2__search', 'mcp__wiki__find', 'mcp__notes2__search', 'read_note']),
    'notes2 search ×2, wiki find',
  );
  assert.equal(outsideSummary([]), '');
});
