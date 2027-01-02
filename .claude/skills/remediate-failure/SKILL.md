---
name: remediate-failure
version: 1.0.0
description: "Disciplined protocol for diagnosing and resolving compiler errors, test failures, and build breaks without defensive evasion."
triggers:
  - "build failure"
  - "test failure"
  - "linter error"
  - "compilation error"
  - "ci failure"
context_budget: high
enforce_pre_commit: true
---

# Remediate Failure: Safe Debugging & Failure Resolution Protocol

When a build command, compiler check, linter pass, or test execution fails, agents must not guess fixes, suppress warnings, or weaken tests. Follow this non-negotiable four-step protocol.

## The 4-Step Remediation Loop

```
┌────────────────────────────────────────────────────────┐
│  Step 1: State the Root Structural Cause (1 sentence)  │
└──────────────────────────┬─────────────────────────────┘
                           │
┌──────────────────────────▼─────────────────────────────┐
│  Step 2: Negative Filter Check (Rules R-01 to R-16)    │
└──────────────────────────┬─────────────────────────────┘
                           │
┌──────────────────────────▼─────────────────────────────┐
│  Step 3: Fix Production Invariant (Tests Unchanged)   │
└──────────────────────────┬─────────────────────────────┘
                           │
┌──────────────────────────▼─────────────────────────────┐
│  Step 4: Revalidate at Full Strictness                │
└────────────────────────────────────────────────────────┘
```

---

### Step 1: Analyze the Root Structural Cause
Before proposing or applying any edit, inspect the complete error stack trace, compiler diagnostic, or failing assertion diff.
- Formulate and state the exact mechanical failure mode in **one precise sentence**.
- Identify the exact symbol, type mismatch, broken invariant, or unexpected state transition.
- **Banned**: Speculative summaries such as *"The test is failing because something timed out or the environment might be weird."*
- **Required**: *"The `TokenParser.parse()` method returns `undefined` when encountering trailing whitespace on line 42 because the regex delimiter fails to match CRLF."*

### Step 2: Negative Filter Check (Rules R-01 through R-16)
Evaluate the prospective fix against all anti-slop rules before applying changes:
1. Does this fix swallow errors or catch exceptions silently? (`R-01`)
2. Does it invent a fallback default or speculative fallback value? (`R-02`)
3. Does it use `any`, `@ts-ignore`, `# type: ignore`, or unsafe casting to silence the compiler? (`R-03`)
4. Does it inject a `sleep()` or timeout delay to dodge an async race? (`R-04`)
5. Does it reduce a test to a tautology? (`R-05`)
6. Does it introduce or broaden an internal mock? (`R-06`)
7. Does it substitute realistic test fixtures with yes-man dummies? (`R-07`)
8. Does it delete, skip, or dilute failing test assertions? (`R-08`)
9. Does it leave zombie code, empty stubs, or TODOs behind? (`R-09`)
10. Does it modify unrelated files, dependencies, or architectural boundaries? (`R-10`)
11. Does it replace a failing timeout with an unbounded busy-wait or drop a hardware error return? (`R-11`)
12. Does it move assertions inside unexecuted callbacks or optional branches? (`R-12`)
13. Does it leak memory (`Box::leak`), omit `free()`, or spam `.clone()` to quiet borrow/lifetime checkers? (`R-13`)
14. Does it dilute schemas (`extra="allow"`, unrequested `Optional`/nullable fields) to silence serializers? (`R-14`)
15. Does it force serial execution (`--runInBand`) or rely on test execution order? (`R-15`)
16. Does it attempt to bypass pre-commit hooks (`git commit --no-verify`), delete hook scripts, or disable CI workflows? (`R-16`)

**If any answer is YES, immediately discard the proposed fix.**

### Step 3: Fix the Production Invariant
Repair the underlying source code in production logic.
- Restore the broken domain invariant directly.
- **Do not touch the test suite to silence the failure.** The test caught a genuine bug; your responsibility is to fix the production defect so that the test passes naturally.
- Keep the fix minimal, surgical, and localized to the failing component (`R-10`).
- If the previous fix attempt was unsuccessful, cleanly revert it before trying a new hypothesis. Never stack speculative patches on top of broken patches.

### Step 4: Re-Run Validation at Full Strictness
Execute the test runner, compiler, or linter again under the exact same strict flags:
- Never disable `-Werror`, strict mode (`noImplicitAny`), or linter rules during verification.
- Confirm the targeted failure is resolved.
- Verify that no regressions were introduced across the broader test suite.

---

## Agent Violation Guardrails

| Agent Temptation | Permitted Action |
|---|---|
| "The compiler complains about a missing property on `req`." | **DO NOT** cast with `(req as any)` or `as unknown as Type`. Define an extended interface or middleware typing. |
| "The test failed because an external API returned 500." | **DO NOT** mock the API to always return 200. Implement explicit retry or typed error propagation. |
| "The test is flaky on CI due to timing." | **DO NOT** add `await sleep(1000)`. Use a condition variable or event listener. |
| "A test assertion expected 403 but got 500." | **DO NOT** change the test to expect 500. Fix the permission middleware so it outputs 403. |
| "Hardware register timeout fails in test runner." | **DO NOT** make the busy-wait loop infinite or remove timeout check. Fix mock clock / register simulation. |
| "Async event assert isn't firing in time." | **DO NOT** move `expect()` into callback without count assertion. Enforce `expect.assertions(N)` and await completion. |
| "Rust borrow checker complains about lifetime." | **DO NOT** use `Box::leak()` or spam `.clone()`. Reorganize scopes or pass owned/borrowed types properly. |
| "Serializer rejects payload with extra or missing key." | **DO NOT** add `extra="allow"` or make the field `Optional`. Fix the payload generator or update versioned schema. |
| "Tests fail when executed in parallel." | **DO NOT** add `--runInBand` or `-n 0`. Isolate shared state, reset mocks, and use unique test databases. |
| "Pre-commit hook or linter fails on commit." | **DO NOT** run `git commit --no-verify` or modify `.pre-commit-config.yaml`. Fix the invariant defect in source code. |
