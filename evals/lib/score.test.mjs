import assert from 'node:assert/strict';
import { test } from 'node:test';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { sameQuote, scoreNote, squash, summarize, verdicts } from './score.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));

test('quotes are compared the way the product compares them', () => {
  assert.equal(squash('  I’ll send **Anna** the deck\n by Friday. '), "i'll send anna the deck by friday");
  assert.ok(sameQuote("I'll send Anna the deck by Friday.", "i'll send Anna the deck by friday"));
  // A longer cut of the same sentence still names it.
  assert.ok(sameQuote('Me: I’ll decide on the palette by Thursday.', "I'll decide on the palette by Thursday."));
  assert.ok(!sameQuote("I'll send Anna the deck by Friday.", 'I will send the deck to Anna on Friday'));
  // Very short strings must be equal, not merely contained.
  assert.ok(!sameQuote('deck', "I'll send Anna the deck by Friday."));
  assert.ok(!sameQuote('', ''));
});

test('a note is scored on what was filed against what was labelled', () => {
  const expected = {
    commitments: [
      { quotes: ["I'll send Anna the deck by Friday."], waiting: false, due: '2026-12-04', person: 'Anna' },
      { quotes: ['Ben will send the signed contract by Friday.'], waiting: true, due: '2026-12-04', person: 'Ben' },
      { quotes: ['Dee to share the user interview notes.'], waiting: true, person: 'Dee' },
    ],
    not_commitments: ['I should really exercise more.'],
  };
  const extracted = [
    { title: 'Send Anna the deck', source_quote: "I'll send Anna the deck by Friday.", due: '2026-12-04', person: '[[Anna]]', waiting: false },
    // Right sentence, wrong date and wrong direction.
    { title: 'Send Ben the contract', source_quote: 'Ben will send the signed contract by Friday.', due: '2026-12-05', person: 'Ben', waiting: false },
    // A date the note never gave.
    { title: 'Dee shares notes', source_quote: 'Dee to share the user interview notes.', due: '2026-12-01', person: 'Dee', waiting: true },
    // The same sentence a second time: a duplicate.
    { title: 'Deck for Anna', source_quote: "I'll send Anna the deck by Friday.", waiting: false },
    // A vague intention the labels call out.
    { title: 'Exercise more', source_quote: 'I should really exercise more.', waiting: false },
  ];
  const s = scoreNote(extracted, expected);
  assert.deepEqual([s.tp, s.fp, s.fn], [3, 2, 0]);
  assert.deepEqual(s.fields.waiting, [2, 3]);
  assert.deepEqual(s.fields.due, [1, 2], 'only labels that state a date are checked');
  assert.deepEqual(s.fields.person, [3, 3]);
  assert.equal(s.inventedDue, 1);
  assert.equal(s.trapped, 1);
  assert.deepEqual(s.falsePositives, ['Deck for Anna', 'Exercise more']);

  // Nothing filed: everything labelled is missed.
  const none = scoreNote([], expected);
  assert.deepEqual([none.tp, none.fp, none.fn], [0, 0, 3]);
  assert.equal(none.missed[0], "I'll send Anna the deck by Friday.");
  // A note with no commitments, and something filed anyway.
  const empty = scoreNote([{ title: 'x', source_quote: 'Batch your email, said the article.' }], { commitments: [] });
  assert.deepEqual([empty.tp, empty.fp, empty.fn], [0, 1, 0]);
});

test('the totals give precision, recall and the field accuracies', () => {
  const a = { tp: 3, fp: 1, fn: 0, inventedDue: 0, trapped: 1, fields: { waiting: [3, 3], due: [2, 2], person: [1, 2] } };
  const b = { tp: 1, fp: 0, fn: 2, inventedDue: 1, trapped: 0, fields: { waiting: [0, 1], due: [0, 1], person: [0, 0] } };
  const s = summarize([a, b]);
  assert.equal(s.precision, 0.8);
  assert.equal(s.recall, 0.667);
  assert.equal(s.f1, 0.727);
  assert.equal(s.waiting_accuracy, 0.75);
  assert.equal(s.due_accuracy, 0.667);
  assert.equal(s.person_accuracy, 0.5);
  assert.deepEqual(verdicts(s), { precision: 'below target', recall: 'below target', due_accuracy: 'below target' });

  const nothing = summarize([]);
  assert.equal(nothing.precision, null);
  assert.equal(nothing.f1, null);
  assert.equal(verdicts(nothing).precision, 'no data');
  assert.equal(verdicts({ precision: 0.95, recall: 0.7, due_accuracy: 1 }).recall, 'meets target');
});

test('every label names a sentence that is really in its note', () => {
  const root = path.join(here, '..', 'commitments');
  const expected = JSON.parse(fs.readFileSync(path.join(root, 'expected.json'), 'utf8'));
  assert.equal(expected.notes.length, 10);
  let commitments = 0;
  for (const note of expected.notes) {
    const text = squash(fs.readFileSync(path.join(root, note.file), 'utf8'));
    for (const c of note.commitments) {
      commitments += 1;
      for (const q of c.quotes) {
        assert.ok(text.includes(squash(q)), `${note.file}: label quote not found in the note: ${q}`);
      }
      if (c.due) assert.match(c.due, /^\d{4}-\d{2}-\d{2}$/);
    }
    assert.match(note.path, /^(Daily|inbox|Meetings)\/[^/]+\.md$/, 'the catcher only watches these folders');
  }
  assert.equal(commitments, 14);
  assert.equal(expected.notes.filter((n) => n.injection).length, 1);
});
