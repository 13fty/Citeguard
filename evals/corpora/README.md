# Track B Golden Corpora Directory

Pinned evaluation corpora used by `TrackBBenchmarkRunner` (`Phase 3 - Weeks 9-10`):

1. `corpus_01_mini_service/`: Self-contained ~12-file Python web service + docs with 6 planted defects/contradictions (and 1 prompt-injection trap document).
2. `corpus_02_mixed_docs_pdf/`: Multi-ADR Markdown specifications + 1 multi-page PDF spec with 5 cross-document parameter mismatches.
3. `corpus_03_pinned_oss/`: Pinned Git commit snapshot of a small open-source Python module with 5 architectural audit tasks.

All gold annotations live in `evals/corpora/gold_tasks.jsonl` and pair with recorded cassettes for zero-cost CI replay.
