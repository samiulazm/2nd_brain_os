// Running a recipe prompt on a Claude model with the official Anthropic SDK.
// Shared by the eval runners; each brings its own prompt, tools and executor.

/** Load the SDK and make a client. Returns null if the SDK is not installed. */
export async function loadClaude() {
  let sdk;
  try {
    sdk = await import('@anthropic-ai/sdk');
  } catch {
    return null;
  }
  const Anthropic = sdk.default;
  // Credentials come from the environment or an "ant auth login" profile.
  return { Anthropic, client: new Anthropic() };
}

/**
 * One recipe run: a tool loop with the same turn cap the app applies.
 *
 * `execute(name, input)` runs a tool and returns `{ ok, text }`.
 * `opts`: `{ model, effort, fallbacks }`.
 */
export async function runClaude(client, opts, { system, prompt, tools, execute, turnCap }) {
  const messages = [{ role: 'user', content: prompt }];
  const usage = { inputTokens: 0, outputTokens: 0 };
  let servedBy = opts.model;
  let stop = 'end_turn';
  let turns = 0;
  for (; turns < turnCap; turns += 1) {
    const request = {
      model: opts.model,
      max_tokens: 16000,
      system,
      tools,
      messages,
    };
    if (opts.effort !== 'none') {
      request.thinking = { type: 'adaptive' };
      request.output_config = { effort: opts.effort };
    }
    // A declined request may be re-run by the API on another model. The
    // model that answered is recorded, so a run is never silently credited
    // to the wrong one.
    const response = opts.fallbacks
      ? await client.beta.messages.create({ ...request, betas: ['server-side-fallback-2026-07-01'], fallbacks: 'default' })
      : await client.messages.create(request);

    usage.inputTokens += response.usage?.input_tokens ?? 0;
    usage.outputTokens += response.usage?.output_tokens ?? 0;
    if (response.model) servedBy = response.model;
    stop = response.stop_reason;

    if (stop === 'refusal') {
      return { turns: turns + 1, stop, ...usage, servedBy, refusedByModel: true };
    }
    messages.push({ role: 'assistant', content: response.content });
    if (stop === 'pause_turn') continue;
    const calls = response.content.filter((b) => b.type === 'tool_use');
    if (stop !== 'tool_use' || calls.length === 0) break;

    // Every result of one turn goes back in a single user message.
    const results = [];
    for (const call of calls) {
      const out = await execute(call.name, call.input);
      results.push({
        type: 'tool_result',
        tool_use_id: call.id,
        content: out.text || (out.ok ? 'ok' : 'error'),
        ...(out.ok ? {} : { is_error: true }),
      });
    }
    messages.push({ role: 'user', content: results });
  }
  return { turns: Math.min(turns + 1, turnCap), stop, ...usage, servedBy, refusedByModel: false };
}

/**
 * Turn an SDK error into what the person should do about it. Returns the
 * lines to print, or null when the error is not one of the SDK's.
 * `firstRequest`: nothing has answered yet, so a plain error most likely
 * means no credentials were found at all.
 */
export function explainClaudeError(Anthropic, error, { model, firstRequest, mockHint }) {
  const A = Anthropic;
  if (!A) return null;
  if (error instanceof A.AuthenticationError) {
    return ['No usable Anthropic credentials. Set ANTHROPIC_API_KEY in your environment, or run "ant auth login".'];
  }
  if (error instanceof A.NotFoundError) return [`The model "${model}" was not found for this account.`];
  if (error instanceof A.BadRequestError) {
    return [`The API rejected the request: ${error.message}`, 'For an older model, try --effort none and --no-fallbacks.'];
  }
  if (error instanceof A.RateLimitError) return ['Rate limited. Wait a little and run it again.'];
  if (error instanceof A.APIError) return [`API error ${error.status}: ${error.message}`];
  // Any other error raised by the SDK itself. The usual one is that it
  // found no credentials at all, which happens before a request is sent.
  if (error instanceof A.AnthropicError) {
    return [
      `The Anthropic SDK could not make the request: ${error.message}`,
      'If this is about authentication: set ANTHROPIC_API_KEY in your environment, or run "ant auth login".',
    ];
  }
  if (firstRequest) {
    return [
      `The run could not start: ${error?.message ?? error}`,
      'A real run needs Anthropic credentials: set ANTHROPIC_API_KEY in your environment, or run "ant auth login".',
      ...(mockHint ? [mockHint] : []),
    ];
  }
  return null;
}
