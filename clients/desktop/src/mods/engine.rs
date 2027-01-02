//! Runs a mod's code: QuickJS compiled to WebAssembly (`guest/`), which [`wasmi`] interprets. It is the
//! same on every system and needs no sandbox of theirs. The module has no imports, so neither a mod
//! nor a fault in QuickJS has anything to reach a file, the network or a program with.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use wasmi::{Config, Linker, Module, Store, StoreLimits, StoreLimitsBuilder, TypedResumableCall, WasmParams, WasmResults};

const WASM: &[u8] = include_bytes!("engine.wasm");
/// The most memory one run has: QuickJS, the mod and all that it makes.
const MEMORY: usize = 32 << 20;
/// How long one run may take. A mod of a few panels takes some 5 ms.
const TIME: Duration = Duration::from_secs(2);
/// What runs between two looks at the clock, in wasmi's fuel: some ms.
const SLICE: u64 = 20_000_000;
/// The longest answer, in bytes.
const ANSWER: usize = 1 << 20;
/// The most of an error that is worth reading.
const ERROR: usize = 400;

pub(super) struct Engine(Module);

type Run = Store<StoreLimits>;

impl Engine {
    pub fn new() -> Result<Self, String> {
        let mut config = Config::default();
        config.consume_fuel(true);
        Module::new(&wasmi::Engine::new(&config), WASM).map(Self).map_err(|error| error.to_string())
    }

    /// What the mod `source` says of itself and shows for its state after `changes`, a JSON object, as
    /// JSON. Each run is a new QuickJS: nothing of one is left to the next, or after it.
    pub fn describe(&self, source: &str, changes: &str) -> Result<String, String> {
        let until = Instant::now() + TIME;
        let mut store = Store::new(self.0.engine(), StoreLimitsBuilder::new().memory_size(MEMORY).build());
        store.limiter(|limits| limits);
        store.set_fuel(SLICE).map_err(broke)?;
        let instance = Linker::new(self.0.engine()).instantiate_and_start(&mut store, &self.0).map_err(broke)?;
        let memory = instance.get_memory(&store, "memory").ok_or("the engine has no memory")?;
        let hand = |store: &mut Run, text: &str| {
            let at = call(store, &instance, "room", text.len() as u32, until)?;
            memory.write(store, at as usize, text.as_bytes()).map_err(|error| error.to_string())?;
            Ok::<u32, String>(at)
        };
        let (source_at, changes_at) = (hand(&mut store, source)?, hand(&mut store, changes)?);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros() as f64;
        let given = (now, source_at, source.len() as u32, changes_at, changes.len() as u32);
        let answer: u64 = call(&mut store, &instance, "run", given, until)?;
        let (at, len) = ((answer >> 32) as usize, answer as u32 as usize);
        if len > ANSWER {
            return Err(format!("what it shows is over {ANSWER} bytes"));
        }
        let answer = memory.data(&store).get(at..).and_then(|rest| rest.get(..len)).ok_or("the engine gave no answer")?;
        let answer = std::str::from_utf8(answer).map_err(|error| error.to_string())?;
        match answer.split_at_checked(1) {
            Some(("+", json)) => Ok(json.to_owned()),
            Some(("-", error)) => Err(said(error)),
            _ => Err("the engine gave no answer".into()),
        }
    }
}

/// Calls the engine's function `name` in slices until it ends, or the time is over.
fn call<P: WasmParams, R: WasmResults>(store: &mut Run, instance: &wasmi::Instance, name: &str, params: P, until: Instant) -> Result<R, String> {
    let function = instance.get_typed_func::<P, R>(&*store, name).map_err(broke)?;
    let mut call = function.call_resumable(&mut *store, params).map_err(broke)?;
    loop {
        call = match call {
            TypedResumableCall::Finished(result) => return Ok(result),
            TypedResumableCall::OutOfFuel(rest) if Instant::now() < until => {
                store.set_fuel(rest.required_fuel().max(SLICE)).map_err(broke)?;
                rest.resume(&mut *store).map_err(broke)?
            }
            TypedResumableCall::OutOfFuel(_) => return Err(format!("it ran for over {} s", TIME.as_secs())),
            TypedResumableCall::HostTrap(_) => return Err("the engine has no host to call".into()),
        };
    }
}

fn broke(error: wasmi::Error) -> String {
    format!("its code broke off: {error}")
}

/// A JavaScript error without the lines of its trace that are not in the file.
fn said(error: &str) -> String {
    let lines: Vec<&str> = error.lines().map(str::trim)
        .filter(|line| !line.is_empty() && !line.contains("eval_script") && !line.ends_with("(native)"))
        .take(3)
        .collect();
    lines.join(" ").chars().take(ERROR).collect()
}
