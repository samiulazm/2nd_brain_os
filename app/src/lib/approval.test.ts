import assert from 'node:assert/strict';
import { test } from 'node:test';

import { PREVIEW_CHARS, describeWrite } from './approval.ts';

test('a write is put to the user in one plain sentence, with what would be written', () => {
  assert.deepEqual(describeWrite({ tool: 'write_note', args: { path: 'Projects/plan.md', content: '# Plan\n' }, exists: false }), {
    key: 'agent.askCreate',
    params: { path: 'Projects/plan.md' },
    preview: '# Plan',
  });
  // The same tool on a note that is already there says so: it would replace it.
  assert.equal(describeWrite({ tool: 'write_note', args: { path: 'Projects/plan.md', content: 'x' }, exists: true }).key, 'agent.askReplace');
  assert.deepEqual(describeWrite({ tool: 'append_to_note', args: { path: 'Daily/today.md', content: '- call the venue' } }), {
    key: 'agent.askAppend',
    params: { path: 'Daily/today.md' },
    preview: '- call the venue',
  });
  assert.deepEqual(
    describeWrite({ tool: 'create_commitment', args: { title: 'Send Anna the deck', person: 'Anna', due: '2026-12-04', source_quote: "I'll send Anna the deck by Friday." } }),
    { key: 'agent.askCommitment', params: { title: 'Send Anna the deck' }, preview: "With: Anna\nDue: 2026-12-04\nI'll send Anna the deck by Friday." },
  );
  assert.equal(describeWrite({ tool: 'create_opportunity', args: { title: 'Founder grant', deadline: '2026-12-20' } }).preview, 'Deadline: 2026-12-20');
  assert.deepEqual(describeWrite({ tool: 'set_memory_status', args: { path: 'brain/commitments/deck.md', status: 'done' } }), {
    key: 'agent.askStatus',
    params: { path: 'brain/commitments/deck.md', status: 'done' },
    preview: '',
  });
  // An outside tool names its connection, and shows exactly what would be sent to it.
  const outside = describeWrite({ tool: 'mcp__wiki__create_page', args: { title: 'Notes' } });
  assert.deepEqual([outside.key, outside.params], ['agent.askOutside', { server: 'wiki', tool: 'create_page' }]);
  assert.match(outside.preview, /"title": "Notes"/);
  assert.equal(describeWrite({ tool: 'something_new', args: {} }).key, 'agent.askOther');

  // A long write is shown up to a limit, and says that it goes on.
  const long = describeWrite({ tool: 'create_capture', args: { content: 'x'.repeat(PREVIEW_CHARS + 50) } });
  assert.equal(long.preview.length, PREVIEW_CHARS + 1);
  assert.ok(long.preview.endsWith('…'));
});
