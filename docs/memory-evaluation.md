# Evaluating Memory Clock

Run the offline regression suite from the repository root.

```sh
cargo test --locked --lib clock_eval_offline -- --nocapture
```

For model quality, start Pluto’s local memory server on port 18092 and run the live suite with the same cases.

```sh
cargo test --locked --lib clock_eval_live -- --ignored --nocapture
```

Each case gets an isolated temporary database. The offline run seeds topic and key annotations with progress facts. It tests consolidation and retrieval without inference. The live run supplies only the user messages to extraction, verification and synthesis, stepping the worker after each message. It bypasses the scheduler and does not measure interactive model replies. A missing model, failed extraction or unsettled queue fails the live run.

## Adding cases

Copy [the starter cases](../tests/memory_cases.json) and set `PLUTO_MEMORY_CASES` to the new JSON path. Keep a separate set of unseen conversations for comparisons. Include corrections, distractors, long gaps, language changes and repeated assertions. Keep each case independent. Use invented messages.

Each message is a tuple of topic, stable key and original user text. Each question defines a retrieval query, zero-based indices for all required sources in `expected`, unrelated indices in `avoid` and case-insensitive substrings in `terms`. An earlier state can be legitimate evidence for a correction. Only put a source in `avoid` when citing it would mix unrelated events.

## Comparing runs

Capture output with the commit, model, quantization and fixture version. Compare like modes and identical fixtures. Each `CLOCK_CASE` JSON line reports the first result’s depth, lookup microseconds, whether every required source is linked, whether any unrelated source is linked and whether all requested terms occur in the returned text. `CLOCK_SCORE` sums each metric independently. Less contamination is better.

- Raw searches the original source archive.
- Flat searches active depth-zero facts, falling back to raw search.
- Clock searches active inner briefs, falling back to flat retrieval.

A single brief can point to more sources than a single raw result. Evidence coverage measures access to original records, not comprehension. Term matching can miss valid paraphrases or reward negated answers. Inspect individual misses and compare model-generated answers separately before drawing conclusions. The built-in offline cases enforce complete clock evidence and term coverage with no listed distractors. Custom and live scores are exploratory.
