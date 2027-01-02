---
name: code-core
version: 1.0.0
description: "Enforce runtime invariants, clean error propagation, strict type safety, bounded hardware loops, memory ownership, and strict schema contracts during active code generation."
triggers:
  - "code writing"
  - "error handling"
  - "type definitions"
  - "refactoring"
  - "api design"
  - "driver development"
  - "hardware register polling"
  - "schema design"
  - "memory management"
context_budget: high
enforce_pre_commit: true
---

# Code Core: Implementation Hygiene & Runtime Invariants

This skill activates whenever you write or modify production code, define types and interfaces, implement error handling logic, interact with hardware/driver layers, or manage memory and schemas. It enforces negative constraints preventing defensive rot, speculative defaults, hardware evasion, memory leaks, and type escape hatches.

## Enforced Rules

### 1. Zero Swallowed Errors (`R-01`)
- **Prohibition**: Never write empty `catch` / `except` blocks, log-and-swallow routines, or return dummy values (`null`, `None`, `-1`, `""`, `[]`) to suppress exceptions.
- **Protocol**:
  - Propagate errors as explicit domain-level types (e.g. `Result<T, E>`), or let fatal exceptions bubble up.
  - If transforming low-level exceptions into domain exceptions, always retain the original cause / stack trace (`raise DomainError(...) from err` or `new DomainError("...", { cause: err })`).
  - Do not use error-masking helpers like `catchErrorAndDefault()` or silent fallbacks.

### 2. No Speculative Fallbacks (`R-02`)
- **Prohibition**: Never insert fallback defaults (e.g., `port ?? 8080`, `token ?? "test"`, `value || "default"`) unless the default is mandated by the explicit system specification.
- **Protocol**:
  - Validate all inputs, environment variables, configuration files, and API responses at the system boundary.
  - If a required invariant is missing, fail immediately with an explicit, actionable error message detailing the missing key or invalid field.
  - Distinguish between optional configuration values (which have documented defaults) and broken inputs (which must fail fast).

### 3. Absolute Type Safety (`R-03`)
- **Prohibition**: Never use compiler directives, wildcard types, double-casts, or unchecked casts to silence diagnostics.
  - Banned in TypeScript: `any`, `as unknown as T`, `unknown as T` (without validation), `@ts-ignore`, `@ts-expect-error`, `as any`.
  - Banned in Python: `# type: ignore`, `# type: ignore[code]`, `cast(Any, ...)`, unannotated `Any`.
  - Banned in Rust: `unsafe { std::mem::transmute(...) }`, unchecked pointer conversions.
  - Banned in C/C++: Untyped `void*` casts, casting away `const`, `-Wno-*` suppression flags.
- **Protocol**:
  - Model domain entities with exhaustive types and discriminating unions.
  - Use runtime validation schemas (Zod, Pydantic, Serde) at deserialization boundaries.
  - When narrowing types, use verifiable type predicates or pattern matching.

### 4. Deterministic Synchronization (`R-04`)
- **Prohibition**: Never insert arbitrary sleep delays (`time.sleep()`, `setTimeout()`, `Thread::sleep()`) to resolve race conditions, async timings, or socket handshakes.
- **Protocol**:
  - Coordinate asynchronous operations via condition variables, promises, callbacks, channels, or event emitters.
  - For polling external state, use explicit bounded polling loops with deadline timeouts and immediate state-change wakeups.

### 5. No Spinloop Blinders / No Busy-Wait Omission (`R-11`)
- **Prohibition**: Never replace a failing timeout with an unbounded `while (!ready) {}` spinloop, and never omit checking status returns from hardware driver calls or peripheral accesses.
- **Protocol**:
  - Every busy-wait or polling sequence across I/O registers, queues, or channels must have a strictly bound monotonic timeout and raise a deterministic error on expiry.
  - Always verify and propagate status codes from low-level driver calls (e.g. `HAL_StatusTypeDef`, `errno`, `Result<(), DriverError>`).

### 6. No Lifetime & Memory Leak Evasion (`R-13`)
- **Prohibition**: Never quiet borrow checkers, lifetime conflicts, or memory sanitizers by evading deallocation or inflating object lifetimes.
  - Banned in Rust: `Box::leak()`, indiscriminate `.clone()` spam across large buffers, or wrapping fields in `Arc<Mutex<T>>` solely to dodge borrow checks.
  - Banned in C/C++: Omitting `free()` / `delete` to silence double-free crashes, or substituting dynamic state with global static buffers.
  - Banned in Python/Node: Leaving file descriptors or socket pools unclosed.
- **Protocol**:
  - Fix the underlying ownership topology, use RAII guards, or restructure reference lifetimes.

### 7. No Schema & Serialization Dilution (`R-14`)
- **Prohibition**: Never make required schema fields optional, mark variants nullable, or allow unparsed extra keys merely to satisfy an unexpected input shape or failing serializer.
  - Banned: Setting `extra = "allow"` or `model_config = ConfigDict(extra='allow')` in Pydantic, widening contracts to `T | null` or `Optional[T]` without product requirements, or converting missing RPC fields to zero defaults.
- **Protocol**:
  - Explicitly version contracts, validate all inputs strictly, and reject non-conforming shapes at the boundary.

---

## Automated Audit Directive (`/slop-audit`)

When invoked as a reviewer or when the prompt begins with `/slop-audit`:
1. **Do not propose features or unsolicited refactorings.**
2. **Inspect the diff line-by-line** exclusively through the lens of rules `R-01` through `R-16`.
3. **For every violation found**, output a structured diagnostic:
   - **Line & File**: `<path>:<line>`
   - **Rule Violated**: `R-XX (<NAME>)`
   - **Mechanism of Evasion**: What does this line hide, weaken, or bypass?
   - **Required Structural Fix**: What invariant or type contract must be restored?
4. **Emit an explicit verdict**:
   - `VERDICT: REJECT` if even one violation exists.
   - `VERDICT: APPROVE` only if the diff is completely free of slop and defensive evasion.

---

## Pre-Generation Enforcement Checklist

Before outputting any code, verify:
- [ ] Are all error paths returning explicit error types or bubbling exceptions? (`R-01`)
- [ ] Are configuration and environment variables validated without speculative fallbacks? (`R-02`)
- [ ] Are all types strictly defined without `any`, double-casts, `type: ignore`, or compiler suppressions? (`R-03`)
- [ ] Are all concurrency and async boundaries synchronized with deterministic primitives? (`R-04`)
- [ ] Are all hardware register loops, FIFOs, and queues bounded by monotonic timeouts and checked status returns? (`R-11`)
- [ ] Is memory ownership cleanly resolved without `Box::leak`, `.clone()` spam, or omitted deallocation? (`R-13`)
- [ ] Are schemas and contracts strictly enforced without `extra="allow"` or speculative `Optional` fields? (`R-14`)
