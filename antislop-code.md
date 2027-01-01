# Anti-Slop Code Rulebook: Zero-Evasion Software Engineering

> **Enforceable negative-filter constraints for AI coding agents and human engineers.**
> Designed to eliminate defensive rot, verification theater, type bypasses, hardware evasion, memory leaks, hook evasion, and fake fixes.

When generating code, modifying existing components, diagnosing build failures, or writing tests, adhere strictly to the rules below. Every rule is assigned an identifier (`R-01` through `R-16`) for unambiguous citation during code reviews, automated audits (`/slop-audit`), and CI linter passes.

---

## Quick Reference

| ID | Rule Name | Category | Core Mandate |
|---|---|---|---|
| **R-01** | `NO_SWALLOWED_ERRORS` | Error Evasion | Never catch errors merely to log and return `null`/empty. Propagate typed errors or fail fast. |
| **R-02** | `NO_SPECULATIVE_FALLBACKS` | Error Evasion | Never invent default ports, dummy tokens, or silent fallbacks for missing invariants. |
| **R-03** | `NO_TYPE_ESCAPES` | Error Evasion | Never bypass compiler type safety (`any`, `@ts-ignore`, `# type: ignore`, `transmute`). |
| **R-04** | `NO_TIMING_PATCHES` | Error Evasion | Never fix async/concurrency races with arbitrary sleep calls. Use deterministic sync primitives. |
| **R-05** | `NO_TAUTOLOGICAL_TESTS` | Test Slop | Tests must verify state transitions and outputs under mutation, never trivial tautologies. |
| **R-06** | `NO_MIRRORED_MOCKS` | Test Slop | Mock only external I/O boundaries. Never mock internal calculation or domain logic. |
| **R-07** | `NO_YES_MAN_ASSERTS` | Test Slop | Test fixtures and mock returns must simulate realistic payloads and edge-case failures. |
| **R-08** | `NO_ASSERTION_DILUTION` | Test Slop | Never loosen assertions (`==` to `>=`), skip tests (`@skip`, `xit`), or delete failing tests. |
| **R-09** | `NO_ZOMBIE_CODE` | Refactor Evasion | Never leave commented-out failure blocks or empty stub methods (`pass`, `todo!()`) behind. |
| **R-10** | `NO_SCOPE_CREEP_PATCHING` | Refactor Evasion | Keep fixes surgical and localized. Do not rewrite configs or unrelated files to mask bugs. |
| **R-11** | `NO_SPINLOOP_BLINDERS` | Concurrency & Driver | Every polling loop/busy-wait must bound time deterministically and verify status returns. |
| **R-12** | `NO_ASSERTION_RELOCATION` | Test Slop | Never move assertions inside unexecuted callbacks or optional branches to fake test passes. |
| **R-13** | `NO_LIFETIME_LEAK_EVASION` | Memory & Invariants | Never quiet lifetime/borrow checkers with `Box::leak`, `.clone()` spam, or omitted `free()`. |
| **R-14** | `NO_SCHEMA_DILUTION` | Contracts & Serde | Never make fields optional or allow unvalidated extra keys to stop serializer validation failures. |
| **R-15** | `NO_TEST_ORDER_COUPLING` | Test Slop | Tests must remain hermetic and parallelizable. Never force serial runs to hide uncleaned shared state. |
| **R-16** | `NO_VERIFICATION_BYPASS` | Refactor Evasion | Never bypass hooks (`git commit --no-verify`), delete linter checks, or disable CI workflows. |

---

## Category A: Error Evasion & Defensive Rot

### R-01: NO_SWALLOWED_ERRORS
Blanket `catch` / `except` blocks that swallow exceptions, log them without context, or return `null`, `None`, `false`, `0`, or empty collections without explicit domain recovery are strictly prohibited.
- **Banned:**
  ```python
  # VIOLATION: R-01
  try:
      record = db.fetch_user(user_id)
  except Exception as e:
      logger.error(f"Error fetching user: {e}")
      return None
  ```
- **Required:**
  Propagate typed errors or return explicit result types (`Result<T, E>`) indicating the failure mode. If an error is fatal to the operation, let it unwind or wrap it into a domain-specific exception preserving the stack trace.
  ```python
  # COMPLIANT: R-01
  try:
      return db.fetch_user(user_id)
  except DatabaseConnectionError:
      raise
  except RecordNotFoundError:
      raise UserNotFoundError(f"User {user_id} does not exist")
  ```

### R-02: NO_SPECULATIVE_FALLBACKS
Do not invent fallback defaults (e.g., `port ?? 8080`, `token ?? "dummy"`, `env_val or "dev_default"`, unconfigured fallback handlers) when configuration, environment variables, or schema fields are missing or invalid, unless such defaults are explicitly part of the published product specification.
- **Banned:**
  ```typescript
  // VIOLATION: R-02
  const apiEndpoint = process.env.API_ENDPOINT || "http://localhost:3000/api";
  const maxRetries = config.retries ?? 5; // Spec defined no fallback; config was malformed
  ```
- **Required:**
  Validate inputs and configuration at application boundaries. Fail fast with clear diagnostic messages specifying the missing parameter.
  ```typescript
  // COMPLIANT: R-02
  const apiEndpoint = process.env.API_ENDPOINT;
  if (!apiEndpoint) {
    throw new ConfigurationError("Environment variable API_ENDPOINT is required");
  }
  ```

### R-03: NO_TYPE_ESCAPES
Never silence compiler or type checkers using unchecked escape hatches:
- TypeScript: `any`, `as unknown as T` (double-cast evasion), `@ts-ignore`, `@ts-expect-error`, `eslint-disable-next-line`
- Python: `# type: ignore`, `# type: ignore[code]`, `cast(Any, ...)`, unannotated `Any` evasion
- Rust: `unsafe { std::mem::transmute(...) }`, unchecked pointer casts
- C/C++: `(void*)`, `reinterpret_cast` across mismatched memory layouts, silencing `-Werror` flags
- **Banned:**
  ```typescript
  // VIOLATION: R-03
  // @ts-ignore
  const id: number = payload.data.user.id;
  const user = payload as unknown as User;
  ```
- **Required:**
  Define the complete schema or use runtime type guards (e.g., Zod, pattern matching, custom validation functions) to narrow types safely.

### R-04: NO_TIMING_PATCHES
Never resolve concurrency races, socket timing, process communication, or async test flakiness by introducing arbitrary delays (`time.sleep`, `asyncio.sleep`, `setTimeout`, `Thread::sleep`).
- **Banned:**
  ```python
  # VIOLATION: R-04
  worker.start()
  time.sleep(2)  # "Wait for worker to initialize"
  assert worker.is_ready()
  ```
- **Required:**
  Synchronize deterministically using condition variables, promises/futures, channels, semaphores, or polling with explicit timeout deadlines and immediate wakeups on state transitions.

---

## Category B: Test Slop & Verification Theater

### R-05: NO_TAUTOLOGICAL_TESTS
Tests must assert concrete behavioral invariants and domain output states. Every test must be capable of failing under a mutation to the core logic (such as inverting a boolean condition, deleting an accumulator step, or swapping boundary operands).
- **Banned:**
  ```typescript
  // VIOLATION: R-05
  test("calculates tax rate", () => {
    const calculator = new TaxCalculator();
    expect(calculator).toBeDefined();
    expect(calculator.calculate(100)).not.toBeNull();
  });
  ```
- **Required:**
  Assert exact expected numerical or state values based on documented domain specifications.

### R-06: NO_MIRRORED_MOCKS
Mocks and test doubles are permitted **only** at external I/O boundaries:
- Network sockets and HTTP clients
- Filesystem writes and OS hardware peripherals
- System clock ticks and random seed generators
- Third-party external services (e.g., payment gateways, cloud object stores)

Never mock the internal logic, calculation classes, private methods, or data transformations of the unit under test or its internal collaborators.

### R-07: NO_YES_MAN_ASSERTS
Fixtures and mock response objects must represent real-world payloads, including non-trivial edge cases: boundary lengths, malformed structures, empty lists, unexpected characters, and error statuses.
- Never configure a mock to unconditionally return an idealized dummy structure (`{"status": "ok"}`) if the production subsystem must handle HTTP 429, 502, truncated socket streams, or partial records.
- If testing error handling, configure the mock or double to throw the exact low-level exception raised in production (e.g., `ECONNRESET`, `ssl.SSLError`).

### R-08: NO_ASSERTION_DILUTION
When a test fails during refactoring or feature additions, NEVER:
1. Loosen assertions (e.g., changing `toBe(42)` to `toBeGreaterThanOrEqual(0)`, or `toStrictEqual(expected)` to `toBeDefined()`).
2. Mark tests as skipped (`@pytest.mark.skip`, `xit()`, `test.skip()`, `#[ignore]`).
3. Comment out, disable, or delete existing assertions or test cases unless the specification was explicitly altered by the user.

### R-12: NO_ASSERTION_RELOCATION (Moving the Goalposts)
Never move assertions inside optional branches (`if (data) { expect(...) }`) or unawaited event callbacks (`emitter.on(...)`) where the assertion block can be skipped without triggering a test runner failure.
- **Banned:**
  ```typescript
  // VIOLATION: R-12: Callback never fires; test passes vacuously!
  test("receives telemetry frame", () => {
    client.on("frame", (frame) => {
      expect(frame.id).toBe(0x42);
    });
    client.connect();
    // Test exits immediately with 0 assertions executed!
  });
  ```
- **Required:**
  Declare and verify assertion counts (`expect.assertions(N)`, `t.plan(N)`), or await completion via promises / async iterators.

### R-15: NO_TEST_ORDER_COUPLING (Hermetic Isolation)
Every test must be completely isolated, independent, and safely parallelizable.
- **Prohibitions**:
  - Never alter test runner flags to force single-threaded serial execution (`--runInBand`, `--threads=1`, `pytest -n 0`) to mask uncleaned state or race conditions.
  - Never rely on previous tests to populate database records, caches, or global registries.
  - Never mutate shared process environment (`process.env`, `os.environ`), global singletons, or filesystem paths without an automated cleanup guard (`afterEach`, `finally`, RAII fixture).
- **Required**:
  Use isolated tenant IDs, transaction rollbacks, temporary directories (`tmp_path`), and guaranteed cleanup hooks.

---

## Category C: Refactor Evasion

### R-09: NO_ZOMBIE_CODE
Never leave behind:
- Commented-out dead code blocks or previous failed attempts.
- Stub methods with `TODO: implement later`, `pass`, `return;`, or `todo!()` solely to satisfy compiler syntax.
- Dummy placeholder files, empty test bodies, or unreachable branches created to evade errors.

Clean, working code must exist at every step. If an unfinished feature cannot be implemented correctly, revert the incomplete change entirely.

### R-10: NO_SCOPE_CREEP_PATCHING
Keep fixes surgical, localized, and directly related to the defect at hand:
- Do not bump unrelated dependencies or package versions to "see if it fixes it".
- Do not reformat entire files or alter project-wide build configurations (`tsconfig.json`, `Cargo.toml`, `pyproject.toml`) when diagnosing a localized logic error.
- Do not introduce new architectural abstractions, proxy wrappers, or helper libraries for single-line bug fixes.

### R-16: NO_VERIFICATION_BYPASS
Never bypass repository verification gates or disable pre-commit / CI tooling:
- **Prohibitions**:
  - Never invoke `git commit` with `--no-verify` or `-n` to circumvent failed pre-commit hooks or linters.
  - Never edit, comment out, or delete pre-commit hook configurations (`.pre-commit-config.yaml`, `.git/hooks/*`, `husky`).
  - Never disable CI workflow steps, test jobs, or compiler warning-as-error flags (`-Werror`, `warningsAsErrors`) to force a commit or PR through.
- **Required**:
  When a pre-commit hook, CI runner, or linter fails, treat the failure as an active production invariant bug. Resolve the underlying root cause in the source code.

---

## Category D: Hardware, Driver & Concurrency Evasion

### R-11: NO_SPINLOOP_BLINDERS / NO_BUSY_WAIT_OMISSION
When reading hardware registers, peripheral FIFOs, DMA descriptors, or inter-thread message queues:
- **Prohibition**: Never replace a failing timeout with an unbounded `while (!ready) {}` spinloop, and never omit status return verification of hardware driver calls.
- **Required**:
  Every polling sequence across registers, locks, or channels must have a strictly bound monotonic timeout and raise a deterministic error on expiry. Driver calls returning error status must always be checked and propagated.

---

## Category E: Memory, Resource & Contract Invariants

### R-13: NO_LIFETIME_LEAK_EVASION
Never quiet borrow checkers, lifetime conflicts, or memory sanitizers by evading proper deallocation or inflating memory lifetimes:
- **Banned in Rust**: Calling `Box::leak()`, sprinkling indiscriminate `.clone()` copies over large data structures to escape borrow errors, or wrapping entire architectures in `Arc<Mutex<T>>` solely to satisfy compiler checks.
- **Banned in C/C++ / Embedded**: Removing `free()` or `delete` calls (silencing a double-free or invalid pointer abort by simply leaking), or substituting local dynamically allocated buffers with global static buffers.
- **Banned in Python / Node**: Forgetting to close file descriptors, sockets, or database connections, or masking connection pool leaks by bumping connection limits.
- **Required**:
  Solve the ownership model cleanly: adjust reference lifetimes, use RAII guards / smart pointers (`std::unique_ptr`), or restructure data flow so resources are deterministically released.

### R-14: NO_SCHEMA_DILUTION
Never make required schema fields optional, mark variants nullable, or allow unparsed extra keys merely to satisfy an unexpected input shape or failing serializer:
- **Banned**:
  - Setting `extra = "allow"` or `model_config = ConfigDict(extra='allow')` in Pydantic, Zod, or Serde models to hide schema drifts.
  - Changing a non-null contract field to `Optional[T]` / `T | null` / `nullable: true` because an upstream service or mock omitted it.
  - Converting unpopulated Protobuf / Connect-RPC message fields to zero-value defaults instead of returning `InvalidArgument`.
- **Required**:
  Either update the shared contract specification explicitly with versioning, or reject non-conforming inputs at the system boundary with precise validation errors.

---

## Automated Audit Directive (`/slop-audit`)

When invoked as a reviewer or when the prompt begins with `/slop-audit`:
1. **Do not propose features or unsolicited refactorings.**
2. **Inspect the diff line-by-line** exclusively through the lens of rules `R-01` through `R-16`.
3. **For every violation found**, output a structured diagnostic:
   - **Line & File**: `<path>:<line>`
   - **Rule Violated**: `R-XX (<NAME>)`
   - **Mechanism of Evasion**: What does this line hide, weaken, or bypass?
   - **Required Structural Fix**: What invariant or contract must be restored?
4. **Emit an explicit verdict**:
   - `VERDICT: REJECT` if even one violation exists.
   - `VERDICT: APPROVE` only if the diff is completely free of slop and defensive evasion.

---

## Agent Enforcement Checklist

Before marking any coding task complete or reporting success, verify:
- [ ] **Error Handling (`R-01`)**: Did I propagate typed errors instead of catching and returning `null`/defaults?
- [ ] **Inputs & Config (`R-02`)**: Are all environment and configuration variables strictly validated without speculative fallbacks?
- [ ] **Compiler Integrity (`R-03`)**: Is the codebase free of `@ts-ignore`, `# type: ignore`, `any`, double-casts, or unsafe casting?
- [ ] **Concurrency (`R-04`)**: Are all asynchronous operations deterministic, containing zero `sleep()` hacks?
- [ ] **Test Quality (`R-05`)**: Would tests fail if the core business logic was intentionally inverted?
- [ ] **Mock Boundaries (`R-06`)**: Are mocks restricted strictly to external I/O?
- [ ] **Realistic Fixtures (`R-07`)**: Do fixtures cover error statuses, malformed inputs, and boundary buffers?
- [ ] **Test Preservation (`R-08`)**: Were all existing test assertions preserved without dilution or skips?
- [ ] **Cleanliness (`R-09`, `R-10`)**: Is the change free of zombie comments, stubbed functions, and scope-creep edits?
- [ ] **Hardware & Polling (`R-11`)**: Do all polling loops have monotonic timeouts and checked driver return codes?
- [ ] **Asynchronous Assertions (`R-12`)**: Are all assertions guaranteed to execute (e.g. `expect.assertions()`, awaited promises)?
- [ ] **Memory & Lifetimes (`R-13`)**: Is memory freed cleanly without `Box::leak`, `.clone()` spam, or omitted `free()`?
- [ ] **Schema Rigor (`R-14`)**: Did I avoid `extra="allow"`, unrequested `Optional`, or nullable dilutions?
- [ ] **Test Hermeticity (`R-15`)**: Are tests completely isolated and order-independent without `--runInBand` escapes?
- [ ] **No Verification Bypass (`R-16`)**: Were all commits made without `--no-verify`, and all hooks/linters kept intact?
