//! Minimal Windows minidump reader (std only): exception, modules, threads, the crashing
//! thread's stack, and a stack scan for return addresses inside loaded modules.

use std::path::Path;

#[derive(Clone, Debug)]
pub struct Module {
    pub name: String,
    pub base: u64,
    pub size: u32,
}

impl Module {
    /// file name without the directory
    pub fn short(&self) -> &str {
        self.name.rsplit(['\\', '/']).next().unwrap_or(&self.name)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Dump {
    pub exception_code: u32,
    pub exception_address: u64,
    /// for access violations: 0 read, 1 write, 8 execute, and the address touched
    pub access: Option<(u64, u64)>,
    pub thread_id: u32,
    pub threads: usize,
    pub modules: Vec<Module>,
    /// return-address candidates found on the crashing thread's stack, innermost first
    pub stack: Vec<u64>,
    /// instruction pointer from the exception context
    pub rip: Option<u64>,
    pub process_create_time: Option<u32>,
}

const SIG: &[u8; 4] = b"MDMP";

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()))
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    b.get(o..o + 8).map(|x| u64::from_le_bytes(x.try_into().unwrap()))
}
fn utf16_string(b: &[u8], rva: usize) -> String {
    let Some(len) = u32_at(b, rva) else { return String::new() };
    let s = rva + 4;
    let Some(raw) = b.get(s..s + len as usize) else { return String::new() };
    let u: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&u)
}

pub fn read(path: &Path) -> Result<Dump, String> {
    let b = std::fs::read(path).map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
    parse(&b)
}

pub fn parse(b: &[u8]) -> Result<Dump, String> {
    if b.len() < 32 || &b[0..4] != SIG {
        return Err("not a minidump (no MDMP signature)".into());
    }
    let n = u32_at(b, 8).unwrap() as usize;
    let dir = u32_at(b, 12).unwrap() as usize;
    let mut d = Dump::default();
    let mut ctx_rva = None;
    let mut threads_at = None;
    let mut memory_list = None;
    for i in 0..n {
        let e = dir + i * 12;
        let (Some(kind), Some(size), Some(rva)) = (u32_at(b, e), u32_at(b, e + 4), u32_at(b, e + 8)) else {
            break;
        };
        let rva = rva as usize;
        match kind {
            // ThreadListStream
            3 => threads_at = Some(rva),
            // ModuleListStream
            4 => {
                let count = u32_at(b, rva).unwrap_or(0) as usize;
                for k in 0..count {
                    let m = rva + 4 + k * 108;
                    let (Some(base), Some(sz), Some(name)) = (u64_at(b, m), u32_at(b, m + 8), u32_at(b, m + 20)) else {
                        break;
                    };
                    d.modules.push(Module { name: utf16_string(b, name as usize), base, size: sz });
                }
            }
            // MemoryListStream
            5 => memory_list = Some(rva),
            // ExceptionStream
            6 => {
                d.thread_id = u32_at(b, rva).unwrap_or(0);
                let r = rva + 8;
                d.exception_code = u32_at(b, r).unwrap_or(0);
                d.exception_address = u64_at(b, r + 16).unwrap_or(0);
                let np = u32_at(b, r + 24).unwrap_or(0);
                if d.exception_code == 0xC000_0005 && np >= 2 {
                    d.access = Some((u64_at(b, r + 32).unwrap_or(0), u64_at(b, r + 40).unwrap_or(0)));
                }
                // ThreadContext location after the 152-byte exception record
                ctx_rva = u32_at(b, rva + 8 + 152 + 4).map(|x| x as usize);
            }
            // MiscInfoStream: ProcessCreateTime when flag 1 is set
            15 => {
                if size >= 24 && u32_at(b, rva + 4).unwrap_or(0) & 1 != 0 {
                    d.process_create_time = u32_at(b, rva + 12);
                }
            }
            _ => {}
        }
    }
    // the crashing thread's stack memory
    let mut rsp = None;
    if let Some(c) = ctx_rva {
        // x64 CONTEXT: Rsp at 0x98, Rip at 0xF8
        rsp = u64_at(b, c + 0x98);
        d.rip = u64_at(b, c + 0xF8);
    }
    let mut stack_mem: Option<(u64, usize, usize)> = None;
    if let Some(t) = threads_at {
        let count = u32_at(b, t).unwrap_or(0) as usize;
        d.threads = count;
        for k in 0..count {
            let e = t + 4 + k * 48;
            if u32_at(b, e) == Some(d.thread_id) {
                let start = u64_at(b, e + 24).unwrap_or(0);
                let size = u32_at(b, e + 32).unwrap_or(0) as usize;
                let rva = u32_at(b, e + 36).unwrap_or(0) as usize;
                stack_mem = Some((start, size, rva));
                if ctx_rva.is_none() {
                    let c = u32_at(b, e + 44).unwrap_or(0) as usize;
                    rsp = u64_at(b, c + 0x98);
                    d.rip = u64_at(b, c + 0xF8);
                }
            }
        }
    }
    let _ = memory_list;
    if let Some((start, size, rva)) = stack_mem {
        let from = rsp.filter(|r| *r >= start && *r < start + size as u64).map_or(0, |r| (r - start) as usize);
        let mut o = from & !7;
        while o + 8 <= size && d.stack.len() < 256 {
            if let Some(v) = u64_at(b, rva + o) {
                if d.module_of(v).is_some() {
                    d.stack.push(v);
                }
            }
            o += 8;
        }
    }
    Ok(d)
}

impl Dump {
    pub fn module_of(&self, a: u64) -> Option<&Module> {
        self.modules.iter().find(|m| a >= m.base && a < m.base + m.size as u64)
    }
    /// `UDK.exe+0x8b4be5`
    pub fn symbolize(&self, a: u64) -> String {
        match self.module_of(a) {
            Some(m) => format!("{}+0x{:x}", m.short(), a - m.base),
            None => format!("0x{:x}", a),
        }
    }
}

pub fn exception_name(code: u32) -> &'static str {
    match code {
        0xC000_0005 => "access violation",
        0xC000_00FD => "stack overflow",
        0xC000_0094 => "integer division by zero",
        0xC000_001D => "illegal instruction",
        0xC000_0374 => "heap corruption",
        0xC000_0409 => "stack buffer overrun",
        0xE06D_7363 => "C++ exception",
        0x8000_0003 => "breakpoint (appError / assertion)",
        _ => "exception",
    }
}
