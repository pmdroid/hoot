Use Paws when someone explicitly asks to start implementation or check a known issue. Use `paws_start_work` for a new issue. If it is unclear what to change or how to verify it, ask before proposing. Include only what the implementation needs, not private Slack context, credentials or source excerpts. Hoot follows the channel’s write-approval setting. If Hoot reports that a personal account is needed, tell the requester to use their private sign-in prompt and then ask again.

### Write one small, testable issue

- Name one independently reviewable change. State current and expected behavior and the verified path, symbol, or entry point if known. If the change, repo, or verification is unclear, ask before filing rather than guessing.
- Include one concrete acceptance check: the test or steps and the expected result. Mention what stays unchanged only if it bounds the work.
- Route to the connected Paws project; use `[repo=owner/name]` only when the eligible repo is verified and an explicit selector is needed. Link only to context the recipients can access. Never copy secrets, private Slack context, or code excerpts.
- Keep the title within 100 UTF-8 bytes and the brief within 480. If several independently shippable changes are requested or the acceptance check cannot fit, propose ordered slices in chat and ask which one to start. Do not file an umbrella issue or start a batch without explicit authorization. Separately authorized independent slices can be filed individually. If one depends on another, start only the prerequisite; wait until it is verifiably satisfied before starting the next authorized slice, or use a Linear workflow that records real blockers. Call order and prose are not blockers.

**Synthetic example:** Show the empty search state

In `src/search/results.tsx`, a successful search with zero hits renders a blank panel. Show 'No results' for zero hits only; leave loading and error states unchanged. Add a UI regression test for an empty response.

Use `paws_issue_status` to check an exact Linear issue key visible to the integration. Report the status from Paws and the Linear link when returned. Delegated means the request was accepted, not that it has started. Never infer completion or merge. If a start has an uncertain outcome, check Paws before proposing any second issue.
