# Store access in async handlers

**Status: standard.** This applies to new features and to existing features you
touch. A change that adds or edits a handler follows it; a change that touches a
handler still calling the store directly converts that call in the same pull
request.

## The rule

`Store` is `std::fs`. In any `async fn` under `src/api/`, never call
`app.store` / `state.store` directly for a method that **takes the writer lock**
or **walks a collection**. Use `store_blocking(...).await?`:

| Call | Inline? | Why |
| --- | --- | --- |
| `put_`, `delete_`, `update_`, `create_`, `ensure_`, `mark_`, `commit_`, `remove_`, `rename_`, `reset_`, `write_` | **No** | take the writer lock |
| `list_`, `merged_`, `has_` | **No** | O(collection) or O(days); `MAX_DOCS = 100_000` |
| `find_` | **No** | `find_invoice_by_number` may rebuild the number index, which takes the writer lock |
| `get_` | Yes | one document, no writer lock |
| `root`, `clone`, `data_dir` | Yes | accessors |

```rust
// A write: clone only if the value is needed after the await.
let customer_for_store = customer.clone();
store_blocking("put_customer", &app.store, move |s| {
    s.put_customer(&customer_for_store)
})
.await?;
Ok(Json(customer).into_response())
```

`store_blocking` maps `StoreError` into `ApiError` through the same `From` the
old `?` used, so the response contract is unchanged. `move` closures must be
`'static`: clone a value you still need afterwards, and capture `Copy` ids by
value.

## Why

The writer lock is an in-process `Mutex` **plus** a cross-process file lock
(`.tatutime.lock`). Acquisition polls every 10 ms with `std::thread::sleep` for
up to **5 s** (`DEFAULT_LOCK_TIMEOUT`). Contention is normal: an import commit, a
backup, a delete, or a second process on the same data directory.

Tokio runs a fixed worker pool (one per CPU by default). Every worker parked in
that sleep is a worker that cannot answer an unrelated request. Enough
concurrent write/list handlers parking pin the whole runtime — an availability
failure that has nothing to do with the endpoint being called. `store_blocking`
moves the call to the blocking pool; the async worker stays free.

`store_blocking`'s own doc comment states the invariant:

> running any of that on an async worker stalls unrelated requests.

## Helpers that return a typed error

Some store helpers map their own errors (`UpdateError<RetainerError>`) or need a
custom status (`NotFound` → `404 timer`). `store_blocking` insists on
`StoreError`, so those use the generic `blocking` with a cloned `Arc` and map
inside:

```rust
let store = app.store.clone();
let now = app.clock.now();
let updated = blocking("update_retainer", move || {
    store
        .update_retainer(id, |r| r.apply(request(now)))
        .map_err(retainer_update_error)
})
.await?;
```

The change is still behaviour-preserving: the same method, arguments and error
mapping, on a different thread.

## Sync helpers

If a synchronous helper needs a store call, make the helper `async` and `await`
it at the call sites (they are already async handlers). Do not leave the call
direct just because the helper is sync on `main`:

```rust
async fn build_draft(...) -> Result<Invoice, ApiError> { ... }
let draft = build_draft(...).await?;
```

## Documented exceptions

A reviewed exception carries the annotation on the call (or the line above) and
a reason in the pull request:

```rust
app.store.get_thing(id)?; // store-blocking: allowed — single document, no lock
```

The policy test reads that marker and skips the call. It is the only escape
hatch; an unannotated write or listing fails `cargo test`.

## Enforcement

[`tests/store_blocking_policy.rs`](../tests/store_blocking_policy.rs) walks
`src/api`, brace-matches every `async fn` body, and fails on a direct forbidden
call. It has its own positive/negative self-check so the scanner cannot silently
stop matching. CI runs it as part of `cargo test --all-targets`.

The rule applies to async code outside `src/api` too (the scheduler and the
reminder jobs run on Tokio tasks); the test's current scope is the API layer,
where the surface is largest.

## Existing code

When you touch a handler that already has a direct write or listing:

1. Classify the call (write, unbounded listing, point read, accessor).
2. Clone values the handler needs after the `await`, or move values it does not.
3. Replace the call with `store_blocking(...).await?`.
4. If it was in a sync helper, make the helper `async` and await its callers.
5. Keep the operation order and the error mapping — this is a thread change, not
   a behaviour change.
6. Run `cargo test --test store_blocking_policy` and the normal gates.

No route, status code, request/response shape, stored byte, config or migration
changes belong in this refactor. If one seems necessary, it is a separate pull
request that names the break.
