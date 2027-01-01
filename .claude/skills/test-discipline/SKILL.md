---
name: test-discipline
version: 1.0.0
description: "Enforce behavioral verification over verification theater, preventing tautological tests, mirrored mocks, assertion dilution, unexecuted callbacks, and test order coupling."
triggers:
  - "test authoring"
  - "test modification"
  - "fixture generation"
  - "mock setups"
  - "test debugging"
  - "async test assertions"
  - "test isolation"
context_budget: high
enforce_pre_commit: true
---

# Test Discipline: Behavioral Verification Over Theater

This skill activates when writing unit tests, integration tests, end-to-end fixtures, or test doubles. It ensures test suites serve as true correctness specifications rather than superficial coverage metrics.

## Enforced Rules

### 1. No Tautological Tests (`R-05`)
- **Prohibition**: Never write assertions that simply confirm memory allocation, object construction, or generic truthiness (e.g., `assert result is not None`, `expect(instance).toBeDefined()`, `assert True`).
- **Protocol**:
  - Apply the **Mutation Rule**: Every test must fail if the underlying business logic is mutated (e.g., changing `+` to `-`, inverting `if (condition)` to `if (!condition)`, or skipping an accumulator step).
  - Assert exact calculated outputs, explicit collection states, and discrete side effects.

### 2. No Mirrored Mocks (`R-06`)
- **Prohibition**: Never mock the internal logic, utility classes, algorithms, or private methods of the component under test or its internal collaborators.
- **Protocol**:
  - Test doubles are permitted **only** at external physical I/O boundaries:
    - Network calls / HTTP endpoints
    - Database drivers / raw sockets
    - Filesystem access and OS clock / timers
    - Hardware peripherals and random entropy generators
  - Execute real domain logic end-to-end against inputs. If a unit is difficult to test without mocking internal methods, the design is coupled and should be refactored into pure functions.

### 3. No "Yes-Man" Asserts & Idealized Fixtures (`R-07`)
- **Prohibition**: Never write mocks that unconditionally return sunny-day dummy objects (`{"status": "ok"}`) just to let execution pass.
- **Protocol**:
  - Fixtures must exercise boundaries: empty buffers, maximum-length strings, malformed schemas, and boundary numeric values (0, -1, `MAX_INT`).
  - When testing error paths, mock doubles must throw exact low-level failure errors (`ECONNRESET`, `TimeoutException`) to verify that recovery logic is robust.

### 4. Zero Assertion Dilution (`R-08`)
- **Prohibition**: When existing tests fail during a refactor or bugfix:
  - **NEVER** weaken assertion criteria (e.g. changing `expect(res).toStrictEqual(expected)` to `expect(res).toBeDefined()`, or replacing `==` with `>=`).
  - **NEVER** mark failing tests as skipped (`@skip`, `xit`, `it.skip`, `#[ignore]`).
  - **NEVER** delete or comment out failing assertions to achieve green CI.
- **Protocol**:
  - A test failure is evidence of a defect in the implementation or an intentional change in product requirements.
  - Test assertions may only be modified if the user has explicitly requested an updated specification.

### 5. No Assertion Relocation / Goalpost Relocation (`R-12`)
- **Prohibition**: Never hide assertions inside event callbacks (`emitter.on(...)`), unawaited promises, or conditional guards (`if (data) { expect(...) }`) where execution can complete cleanly without running the assert block.
- **Protocol**:
  - Declare and enforce explicit assertion counts in async tests (`expect.assertions(N)` in Jest, `t.plan(N)` in AVA/Tape).
  - Await promises or event dispatch deterministically before asserting (e.g. `const [val] = await once(emitter, "ready"); expect(val).toBe(42)`).

### 6. No Test Order Coupling / Force Serial Execution (`R-15`)
- **Prohibition**: Never disable test concurrency or parallel runners (`--runInBand`, `--threads=1`, `pytest -n 0`) to mask uncleaned shared state or race conditions.
  - Never allow a test to depend on the execution order or side effects of preceding tests.
  - Never mutate shared process environment (`process.env`, `os.environ`), databases, or filesystem paths without an automated, guaranteed cleanup hook (`afterEach`, `finally`, RAII fixture).
- **Protocol**:
  - Design every test case to be completely hermetic, independent, and safe to execute in randomized or parallel test runners.

## Test Authoring Checklist

Before committing tests, verify:
- [ ] Would this test fail if the core business logic operator was inverted? (`R-05`)
- [ ] Are all mocks isolated to external I/O boundaries rather than internal domain helpers? (`R-06`)
- [ ] Do fixtures contain realistic edge cases and failure modes? (`R-07`)
- [ ] Have all existing test assertions and test cases been strictly retained without dilution or skipping? (`R-08`)
- [ ] Are async assertions guaranteed to execute with verified assertion counts or awaited promises? (`R-12`)
- [ ] Are all tests hermetic, parallelizable, and free of `--runInBand` or shared-state leaks? (`R-15`)
