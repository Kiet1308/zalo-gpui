//! Runs the sync cipher that the web client downloads, in a sandboxed interpreter with no file or network access.
//!
//! The module was built with wasm-bindgen, so it expects a table of JS objects. Only the few kinds it really
//! uses exist here: byte arrays, errors, and a `crypto` object for random numbers.

use crate::{Error, Result};
use std::{cell::RefCell, rc::Rc};
use wasmi::{
    Caller, Config, Engine, Extern, Func, Instance, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, Val,
};

#[derive(Clone)]
enum Bytes {
    Own {
        data: Rc<RefCell<Vec<u8>>>,
        start: usize,
        len: usize,
    },
    /// A window into the module's own memory.
    Wasm {
        start: usize,
        len: usize,
    },
}

#[derive(Clone)]
enum Obj {
    Undefined,
    Null,
    Bool,
    Text(String),
    Bytes(Bytes),
    /// `globalThis`, `crypto`, the memory, its buffer, plain objects: told apart only by how they are used.
    Opaque,
}

struct Host {
    heap: Vec<Obj>,
    free: Vec<usize>,
    memory: Option<Memory>,
    limits: StoreLimits,
    panic: String,
}

/// Slots below this hold `undefined`, `null`, `true` and `false` at fixed places.
const FIRST: usize = 132;

impl Host {
    fn new() -> Self {
        let mut heap = vec![Obj::Undefined; FIRST];
        heap[129] = Obj::Null;
        heap[130] = Obj::Bool;
        heap[131] = Obj::Bool;
        let limits = StoreLimitsBuilder::new().memory_size(256 << 20).build();
        Self { heap, free: vec![], memory: None, limits, panic: String::new() }
    }

    fn add(&mut self, o: Obj) -> i32 {
        match self.free.pop() {
            Some(i) => {
                self.heap[i] = o;
                i as i32
            }
            None => {
                self.heap.push(o);
                self.heap.len() as i32 - 1
            }
        }
    }

    fn get(&self, i: i32) -> Obj {
        self.heap.get(i as usize).cloned().unwrap_or(Obj::Undefined)
    }

    fn drop_ref(&mut self, i: i32) {
        let i = i as usize;
        if i >= FIRST && i < self.heap.len() && !self.free.contains(&i) {
            self.heap[i] = Obj::Undefined;
            self.free.push(i);
        }
    }
}

fn trap(msg: impl Into<String>) -> wasmi::Error {
    wasmi::Error::new(msg.into())
}

fn memory(c: &Caller<Host>) -> Result<Memory, wasmi::Error> {
    c.data().memory.ok_or_else(|| trap("memory not ready"))
}

fn read(c: &Caller<Host>, at: usize, len: usize) -> Result<Vec<u8>, wasmi::Error> {
    let end = at.checked_add(len).ok_or_else(|| trap("range"))?;
    memory(c)?.data(c).get(at..end).map(<[u8]>::to_vec).ok_or_else(|| trap("read out of bounds"))
}

fn load(c: &Caller<Host>, b: &Bytes) -> Result<Vec<u8>, wasmi::Error> {
    match b {
        Bytes::Wasm { start, len } => read(c, *start, *len),
        Bytes::Own { data, start, len } => {
            data.borrow().get(*start..start + len).map(<[u8]>::to_vec).ok_or_else(|| trap("slice out of bounds"))
        }
    }
}

/// Writes into a byte array object, which may be a window into the module's memory.
fn store(c: &mut Caller<Host>, b: &Bytes, offset: usize, src: &[u8]) -> Result<(), wasmi::Error> {
    match b {
        Bytes::Wasm { start, len } => {
            if offset + src.len() > *len {
                return Err(trap("set out of bounds"));
            }
            memory(c)?.write(c, start + offset, src).map_err(|_| trap("write out of bounds"))
        }
        Bytes::Own { data, start, len } => {
            if offset + src.len() > *len {
                return Err(trap("set out of bounds"));
            }
            data.borrow_mut()[start + offset..start + offset + src.len()].copy_from_slice(src);
            Ok(())
        }
    }
}

fn own(data: Vec<u8>) -> Obj {
    let len = data.len();
    Obj::Bytes(Bytes::Own { data: Rc::new(RefCell::new(data)), start: 0, len })
}

fn bytes_at(c: &Caller<Host>, i: i32) -> Result<Bytes, wasmi::Error> {
    match c.data().get(i) {
        Obj::Bytes(b) => Ok(b),
        _ => Err(trap("expected bytes")),
    }
}

/// One imported function. Names carry a signature hash that changes between builds, so most match without it.
fn call(name: &str, c: &mut Caller<Host>, args: &[Val]) -> Result<i32, wasmi::Error> {
    let a = |i: usize| args.get(i).and_then(Val::i32).unwrap_or(0);
    let u = |i: usize| a(i) as u32 as usize;
    let base = match name.rsplit_once('_') {
        Some((head, hash)) if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => head,
        _ => name,
    };
    Ok(match base {
        "__wbindgen_object_drop_ref" => {
            c.data_mut().drop_ref(a(0));
            0
        }
        "__wbindgen_object_clone_ref" => {
            let o = c.data().get(a(0));
            c.data_mut().add(o)
        }
        "__wbindgen_string_new" => {
            let text = String::from_utf8_lossy(&read(c, u(0), u(1))?).into_owned();
            c.data_mut().add(Obj::Text(text))
        }
        "__wbindgen_is_object" => matches!(c.data().get(a(0)), Obj::Opaque | Obj::Bytes(_)) as i32,
        "__wbindgen_is_string" => matches!(c.data().get(a(0)), Obj::Text(_)) as i32,
        "__wbindgen_is_undefined" => matches!(c.data().get(a(0)), Obj::Undefined) as i32,
        "__wbindgen_is_function" => 0,
        "__wbindgen_throw" => {
            let text = String::from_utf8_lossy(&read(c, u(0), u(1))?).into_owned();
            return Err(trap(text));
        }
        "__wbg_error" => {
            c.data_mut().panic = String::from_utf8_lossy(&read(c, u(0), u(1))?).into_owned();
            0
        }
        // No Node here: the random source falls through to the browser `crypto` object.
        "__wbg_process" | "__wbg_versions" | "__wbg_node" | "__wbg_msCrypto" => c.data_mut().add(Obj::Undefined),
        "__wbg_static_accessor_GLOBAL_THIS" => c.data_mut().add(Obj::Opaque),
        "__wbg_static_accessor_GLOBAL" | "__wbg_static_accessor_WINDOW" | "__wbg_static_accessor_SELF" => 0,
        "__wbg_crypto" | "__wbindgen_memory" | "__wbg_buffer" | "__wbindgen_number_new" => {
            c.data_mut().add(Obj::Opaque)
        }
        "__wbg_newwithlength" => {
            if u(0) > 1 << 20 {
                return Err(trap("buffer too large"));
            }
            c.data_mut().add(own(vec![0; u(0)]))
        }
        "__wbg_newwithbyteoffsetandlength" => {
            let window = Bytes::Wasm { start: u(1), len: u(2) };
            c.data_mut().add(Obj::Bytes(window))
        }
        "__wbg_subarray" => {
            let (from, to) = (u(1), u(2));
            let cut = match bytes_at(c, a(0))? {
                Bytes::Own { data, start, len } if from <= to && to <= len => {
                    Bytes::Own { data, start: start + from, len: to - from }
                }
                Bytes::Wasm { start, len } if from <= to && to <= len => {
                    Bytes::Wasm { start: start + from, len: to - from }
                }
                _ => return Err(trap("subarray out of bounds")),
            };
            c.data_mut().add(Obj::Bytes(cut))
        }
        "__wbg_getRandomValues" | "__wbg_randomFillSync" => {
            let target = bytes_at(c, a(1))?;
            let len = match &target {
                Bytes::Own { len, .. } | Bytes::Wasm { len, .. } => *len,
            };
            let mut rnd = vec![0; len];
            getrandom::fill(&mut rnd).map_err(|_| trap("rng"))?;
            store(c, &target, 0, &rnd)?;
            0
        }
        "__wbg_set" => match (c.data().get(a(0)), c.data().get(a(1))) {
            // Uint8Array.set(source, offset)
            (Obj::Bytes(to), Obj::Bytes(from)) => {
                let data = load(c, &from)?;
                store(c, &to, u(2), &data)?;
                0
            }
            // object[key] = value, both handed over
            _ => {
                c.data_mut().drop_ref(a(1));
                c.data_mut().drop_ref(a(2));
                0
            }
        },
        "__wbg_new" => {
            // `new Uint8Array(x)` copies a byte array and wraps a buffer; objects, arrays and errors take nothing.
            let o = match (args.is_empty(), c.data().get(a(0))) {
                (true, _) => Obj::Opaque,
                (false, Obj::Bytes(b)) => own(load(c, &b)?),
                (false, _) => {
                    let len = memory(c)?.data(&*c).len();
                    Obj::Bytes(Bytes::Wasm { start: 0, len })
                }
            };
            c.data_mut().add(o)
        }
        "__wbg_push" => 0,
        // Text of an error's stack: an empty string.
        "__wbg_stack" => {
            let mem = memory(c)?;
            mem.write(&mut *c, u(0), &[0; 8]).map_err(|_| trap("write out of bounds"))?;
            0
        }
        _ => return Err(trap(format!("unsupported import {name}"))),
    })
}

pub struct ZProto {
    store: Store<Host>,
    instance: Instance,
}

pub struct KeyPair {
    pub public: Vec<u8>,
    pub private: Vec<u8>,
}

fn fail(e: impl std::fmt::Display) -> Error {
    Error::Other(format!("Module đồng bộ của Zalo không chạy được: {e}"))
}

impl ZProto {
    pub fn new(wasm: &[u8]) -> Result<Self> {
        let engine = Engine::new(&Config::default());
        let module = Module::new(&engine, wasm).map_err(fail)?;
        let mut store = Store::new(&engine, Host::new());
        store.limiter(|h| &mut h.limits);
        let mut linker = Linker::new(&engine);
        for import in module.imports() {
            let Some(ty) = import.ty().func().cloned() else {
                return Err(fail(format!("unexpected import {}", import.name())));
            };
            let name = import.name().to_owned();
            let returns = !ty.results().is_empty();
            let f = Func::new(&mut store, ty, move |mut c: Caller<Host>, args, out| {
                let v = call(&name, &mut c, args)?;
                if returns {
                    out[0] = Val::I32(v);
                }
                Ok(())
            });
            linker.define(import.module(), import.name(), f).map_err(fail)?;
        }
        let instance = linker.instantiate_and_start(&mut store, &module).map_err(fail)?;
        let memory = instance.get_export(&store, "memory").and_then(Extern::into_memory);
        store.data_mut().memory = Some(memory.ok_or_else(|| fail("no memory"))?);
        Ok(Self { store, instance })
    }

    fn run(&mut self, name: &str, args: &[i32]) -> Result<i32> {
        let f = self.instance.get_func(&self.store, name).ok_or_else(|| fail(format!("missing {name}")))?;
        let args: Vec<Val> = args.iter().map(|a| Val::I32(*a)).collect();
        let mut out = vec![Val::I32(0); f.ty(&self.store).results().len()];
        f.call(&mut self.store, &args, &mut out).map_err(|e| {
            let panic = std::mem::take(&mut self.store.data_mut().panic);
            if panic.is_empty() { fail(e) } else { fail(panic) }
        })?;
        Ok(out.first().and_then(Val::i32).unwrap_or(0))
    }

    /// Copies `data` in. The module frees it.
    fn pass(&mut self, data: &[u8]) -> Result<[i32; 2]> {
        let ptr = self.run("__wbindgen_export_2", &[data.len() as i32, 1])?;
        let memory = self.store.data().memory.ok_or_else(|| fail("no memory"))?;
        memory.write(&mut self.store, ptr as u32 as usize, data).map_err(fail)?;
        Ok([ptr, data.len() as i32])
    }

    /// Calls an export that writes `Result<pointer, error>` to the stack.
    fn produce(&mut self, name: &str, args: &[i32]) -> Result<i32> {
        let ret = self.run("__wbindgen_add_to_stack_pointer", &[-16])?;
        let result = self.run(name, &[&[ret], args].concat()).and_then(|_| {
            let memory = self.store.data().memory.ok_or_else(|| fail("no memory"))?;
            let mut out = [0; 12];
            memory.read(&self.store, ret as u32 as usize, &mut out).map_err(fail)?;
            let word = |i: usize| i32::from_le_bytes([out[i], out[i + 1], out[i + 2], out[i + 3]]);
            if word(8) != 0 {
                return Err(match self.store.data().get(word(4)) {
                    Obj::Text(t) => fail(t),
                    _ => fail("decrypt failed"),
                });
            }
            Ok(word(0))
        });
        self.run("__wbindgen_add_to_stack_pointer", &[16])?;
        result
    }

    /// Reads a byte array property of an object living in the module.
    fn field(&mut self, getter: &str, ptr: i32) -> Result<Vec<u8>> {
        let index = self.run(getter, &[ptr])?;
        let Obj::Bytes(b) = self.store.data().get(index) else { return Err(fail("expected bytes")) };
        let data = match b {
            Bytes::Own { data, start, len } => data.borrow()[start..start + len].to_vec(),
            Bytes::Wasm { start, len } => {
                let memory = self.store.data().memory.ok_or_else(|| fail("no memory"))?;
                let mut out = vec![0; len];
                memory.read(&self.store, start, &mut out).map_err(fail)?;
                out
            }
        };
        self.store.data_mut().drop_ref(index);
        Ok(data)
    }

    pub fn key_pair(&mut self) -> Result<KeyPair> {
        let p = self.produce("zprotoEd25519GenerateKeyPair", &[])?;
        Ok(KeyPair {
            public: self.field("zprotoed25519keypair_publicKey", p)?,
            private: self.field("zprotoed25519keypair_privateKey", p)?,
        })
    }

    /// Opens the first chunk. Returns its text and the record that opens the rest.
    pub fn open_metadata(&mut self, chunk: &[u8], id: &KeyPair, ephemeral: &KeyPair) -> Result<(Vec<u8>, Vec<u8>)> {
        let parts =
            [self.pass(chunk)?, self.pass(&id.public)?, self.pass(&id.private)?, self.pass(&ephemeral.private)?];
        let args: Vec<i32> = parts.concat().into_iter().chain([0, 0]).collect();
        let p = self.produce("zprotoSync2DecryptMetadata", &args)?;
        Ok((
            self.field("zprotosyncmetadatadecrypted_plaintext", p)?,
            self.field("zprotosyncmetadatadecrypted_sessionRecord", p)?,
        ))
    }

    pub fn open_message(&mut self, chunk: &[u8], record: &[u8]) -> Result<Vec<u8>> {
        let args = [self.pass(chunk)?, self.pass(record)?].concat();
        let p = self.produce("zprotoSync2DecryptMessage", &args)?;
        self.field("zprotosyncmessagedecrypted_plaintext", p)
    }
}
