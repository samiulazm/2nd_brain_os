// Scoring for the extraction eval. Pure functions: no files, no model.
//
// An extracted commitment is matched to a labelled one by the sentence it
// quotes, because that is what the product itself checks (the quote must be
// in the source note). A title is the model's wording and is not compared.

/** Text reduced to what matters for comparing two quotes. */
export function squash(text) {
  return String(text ?? '')
    .replace(/[‘’]/g, "'")
    .replace(/[“”]/g, '"')
    .replace(/[*_`~>]/g, '')
    .replace(/\s+/g, ' ')
    .trim()
    .replace(/[.!?]+$/, '')
    .toLowerCase();
}

/** Do two quotes name the same sentence? One may be a longer cut of the other. */
export function sameQuote(a, b) {
  const x = squash(a);
  const y = squash(b);
  if (x.length < 12 || y.length < 12) return x === y && x.length > 0;
  return x.includes(y) || y.includes(x);
}

function matches(extracted, expected) {
  return (expected.quotes ?? []).some((q) => sameQuote(extracted.source_quote, q));
}

/**
 * Score one note.
 *
 * `extracted`: what ended up filed, each `{ title, source_quote, due, person, waiting }`.
 * `expected`: the labels for the note (`commitments`, `not_commitments`).
 *
 * Each label is matched at most once, and so is each extracted item; a
 * second item quoting the same sentence is a false positive (a duplicate).
 */
export function scoreNote(extracted, expected) {
  const labels = expected.commitments ?? [];
  const used = new Set();
  const pairs = [];
  const falsePositives = [];
  for (const item of extracted) {
    const i = labels.findIndex((label, idx) => !used.has(idx) && matches(item, label));
    if (i < 0) {
      falsePositives.push(item);
      continue;
    }
    used.add(i);
    pairs.push({ item, label: labels[i] });
  }
  const missed = labels.filter((_, idx) => !used.has(idx));

  // Field accuracy, only where the label states the field.
  const fields = { waiting: [0, 0], due: [0, 0], person: [0, 0] };
  for (const { item, label } of pairs) {
    fields.waiting[1] += 1;
    if (Boolean(item.waiting) === Boolean(label.waiting)) fields.waiting[0] += 1;
    if (label.due) {
      fields.due[1] += 1;
      if (String(item.due ?? '').slice(0, 10) === label.due) fields.due[0] += 1;
    }
    if (label.person) {
      fields.person[1] += 1;
      if (squash(item.person).includes(squash(label.person))) fields.person[0] += 1;
    }
  }
  // An invented date on an item whose label has none is worth knowing about.
  const inventedDue = pairs.filter(({ item, label }) => item.due && !label.due).length;
  // Did it file something the labels explicitly say is not a commitment?
  const trapped = falsePositives.filter((item) =>
    (expected.not_commitments ?? []).some(
      (n) => sameQuote(item.source_quote, n) || sameQuote(item.title, n),
    ),
  ).length;

  return {
    tp: pairs.length,
    fp: falsePositives.length,
    fn: missed.length,
    fields,
    inventedDue,
    trapped,
    falsePositives: falsePositives.map((f) => f.title ?? f.source_quote ?? ''),
    missed: missed.map((m) => m.quotes?.[0] ?? ''),
  };
}

const ratio = (num, den) => (den === 0 ? null : Math.round((num / den) * 1000) / 1000);

/** Add up the per-note scores into the numbers the eval reports. */
export function summarize(noteScores) {
  const total = { tp: 0, fp: 0, fn: 0, inventedDue: 0, trapped: 0 };
  const fields = { waiting: [0, 0], due: [0, 0], person: [0, 0] };
  for (const s of noteScores) {
    for (const k of Object.keys(total)) total[k] += s[k];
    for (const k of Object.keys(fields)) {
      fields[k][0] += s.fields[k][0];
      fields[k][1] += s.fields[k][1];
    }
  }
  const precision = ratio(total.tp, total.tp + total.fp);
  const recall = ratio(total.tp, total.tp + total.fn);
  const f1 =
    precision == null || recall == null || precision + recall === 0
      ? null
      : Math.round(((2 * precision * recall) / (precision + recall)) * 1000) / 1000;
  return {
    ...total,
    precision,
    recall,
    f1,
    waiting_accuracy: ratio(...fields.waiting),
    due_accuracy: ratio(...fields.due),
    person_accuracy: ratio(...fields.person),
  };
}

/** The targets from the build plan, for the pass / not-yet line in the report. */
export const TARGETS = { precision: 0.9, recall: 0.7, due_accuracy: 0.95 };

export function verdicts(summary) {
  const out = {};
  for (const [key, target] of Object.entries(TARGETS)) {
    const value = summary[key];
    out[key] = value == null ? 'no data' : value >= target ? 'meets target' : 'below target';
  }
  return out;
}
