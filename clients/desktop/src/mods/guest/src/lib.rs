//! QuickJS and nothing else. The module imports nothing, so the code of a mod reaches only what the
//! host hands to [`run`], and the host reads only what that returns.

use rquickjs::{CatchResultExt, CaughtError, Context, Function, Module, Runtime, Value};
use std::{slice, sync::atomic::{AtomicU64, Ordering::Relaxed}};

/// What `Date` reads, in the bits of an `f64`.
static NOW: AtomicU64 = AtomicU64::new(0);

/// The clock that rquickjs asks its host for, in microseconds since 1970.
#[unsafe(no_mangle)]
extern "C" fn __rquickjs_host_now_us() -> f64 {
    f64::from_bits(NOW.load(Relaxed))
}

/// What a mod says of itself, with what it shows for its state after the changes to it.
const DESCRIBE: &str = r#"(mod, changes) => {
    const { state, view, ...rest } = mod;
    if (typeof view !== "function") throw new TypeError("the default export needs a view function");
    return JSON.stringify({ ...rest, view: view({ ...state, ...JSON.parse(changes) }) }, (key, value) => {
        if (typeof value === "function") throw new TypeError(`${key} is a function, and only view can be one`);
        return value;
    });
}"#;

/// Room for `len` bytes that the host fills before it calls [`run`].
#[unsafe(no_mangle)]
extern "C" fn room(len: usize) -> *mut u8 {
    Box::leak(vec![0; len].into_boxed_slice()).as_mut_ptr()
}

/// Describes the mod whose source and changed state the host put in two [`room`]s. Returns where the
/// answer is and its length, in the high and the low half: `+` and JSON, or `-` and what went wrong.
#[unsafe(no_mangle)]
unsafe extern "C" fn run(now: f64, source: *const u8, source_len: usize, changes: *const u8, changes_len: usize) -> u64 {
    NOW.store(now.to_bits(), Relaxed);
    let (source, changes) = unsafe { (slice::from_raw_parts(source, source_len), slice::from_raw_parts(changes, changes_len)) };
    let answer = match describe(source, changes) {
        Ok(json) => format!("+{json}"),
        Err(error) => format!("-{error}"),
    };
    let answer = Box::leak(answer.into_bytes().into_boxed_slice());
    (answer.as_ptr() as u64) << 32 | answer.len() as u64
}

fn describe(source: &[u8], changes: &[u8]) -> Result<String, String> {
    let changes = std::str::from_utf8(changes).map_err(|error| error.to_string())?;
    let runtime = Runtime::new().map_err(|error| error.to_string())?;
    runtime.set_max_stack_size(256 * 1024);
    let context = Context::full(&runtime).map_err(|error| error.to_string())?;
    context.with(|ctx| {
        let said = |error: CaughtError| error.to_string();
        let describe: Function = ctx.eval(DESCRIBE).catch(&ctx).map_err(said)?;
        let (module, ran) = Module::declare(ctx.clone(), "mod.js", source).and_then(Module::eval).catch(&ctx).map_err(said)?;
        ran.finish::<()>().catch(&ctx).map_err(said)?;
        let exported: Value = module.get("default").catch(&ctx).map_err(said)?;
        describe.call((exported, changes)).catch(&ctx).map_err(said)
    })
}
