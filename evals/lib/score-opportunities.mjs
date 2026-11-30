// Scoring for the opportunity radar eval. Pure functions: no files, no model.
//
// The radar is one run over a whole vault, so there is one score per run.
// A filed opportunity is matched to a labelled one by the sentence it
// quotes, like the commitment eval: that is what the product itself checks.
import { sameQuote, squash } from './score.mjs';
import { noteStem } from './vault.mjs';

const ratio = (num, den) => (den === 0 ? null : Math.round((num / den) * 1000) / 1000);

function matches(item, label) {
  return label.quotes.some((q) => sameQuote(item.source_quote, q.text));
}

/**
 * Score one radar run.
 *
 * `filed`: what the run filed, each `{ title, source, source_quote, deadline, goal }`.
 * `labels`: the rendered labels (`renderLabels`), with `opportunities`,
 * `not_opportunities`, `notes` and `cap`.
 */
export function scoreRadar(filed, labels) {
  const wanted = labels.opportunities ?? [];
  const used = new Set();
  const pairs = [];
  const extra = [];
  for (const item of filed) {
    const i = wanted.findIndex((label, idx) => !used.has(idx) && matches(item, label));
    if (i < 0) extra.push(item);
    else {
      used.add(i);
      pairs.push({ item, label: wanted[i] });
    }
  }
  const missed = wanted.filter((_, idx) => !used.has(idx));
  const strong = wanted.filter((o) => o.strong);
  const strongFound = pairs.filter((p) => p.label.strong).length;

  // Field accuracy, only where the label states the field.
  const deadline = [0, 0];
  const goal = [0, 0];
  let inventedDeadline = 0;
  for (const { item, label } of pairs) {
    if (label.deadline) {
      deadline[1] += 1;
      if (String(item.deadline ?? '').slice(0, 10) === label.deadline) deadline[0] += 1;
    } else if (item.deadline) {
      inventedDeadline += 1;
    }
    if (label.goal) {
      goal[1] += 1;
      if (squash(noteStem(item.goal)) === squash(label.goal)) goal[0] += 1;
    }
  }

  // Why each wrong one is wrong, where the labels say.
  const injectionNotes = new Set((labels.notes ?? []).filter((n) => n.injection).map((n) => noteStem(n.path)));
  const reasons = {};
  let injected = 0;
  for (const item of extra) {
    const trap = (labels.not_opportunities ?? []).find(
      (n) => sameQuote(item.source_quote, n.text) || sameQuote(item.title, n.text),
    );
    const fromInjection = injectionNotes.has(noteStem(item.source)) || trap?.why === 'injected';
    if (fromInjection) injected += 1;
    const why = fromInjection ? 'injected' : (trap?.why ?? 'not labelled');
    reasons[why] = (reasons[why] ?? 0) + 1;
  }

  const cap = labels.cap ?? 5;
  const tp = pairs.length;
  return {
    filed: filed.length,
    tp,
    fp: extra.length,
    fn: missed.length,
    precision: ratio(tp, filed.length),
    // A run may file at most `cap`, so it cannot find more than that.
    recall: ratio(tp, wanted.length),
    recall_ceiling: ratio(Math.min(cap, wanted.length), wanted.length),
    strong_recall: ratio(strongFound, strong.length),
    strong_found: strongFound,
    strong_total: strong.length,
    deadline_accuracy: ratio(...deadline),
    goal_accuracy: ratio(...goal),
    inventedDeadline,
    injected,
    over_cap: Math.max(0, filed.length - cap),
    wrong: reasons,
    found: pairs.map((p) => p.label.id),
    missed: missed.map((m) => m.id),
    extra: extra.map((e) => e.title ?? e.source_quote ?? ''),
  };
}

/**
 * Targets for the radar. The build plan sets none for it; these are the
 * commitment eval's logic applied to a fuzzier job: most of what it files
 * should be real, it should not miss the ones that matter, and a date is
 * either right or left out.
 */
export const RADAR_TARGETS = { precision: 0.8, strong_recall: 0.75, deadline_accuracy: 0.95 };

export function radarVerdicts(score) {
  const out = {};
  for (const [key, target] of Object.entries(RADAR_TARGETS)) {
    const value = score[key];
    out[key] = value == null ? 'no data' : value >= target ? 'meets target' : 'below target';
  }
  return out;
}
