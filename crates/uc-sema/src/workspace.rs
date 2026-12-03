//! The workspace: every file's declaration summary, global lookup tables, and a parse cache
//! for function bodies.

use crate::index::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use uc_syntax::ast::File;

/// Semantic type of an expression or declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ty {
    Byte,
    Int,
    Bool,
    Float,
    Str,
    Name,
    /// instance of a class (lower-case class name)
    Object(String),
    /// `class<Meta>`
    Class(Option<String>),
    Struct(FileId, u32),
    Enum(FileId, u32),
    Array(Box<Ty>),
    Delegate(String),
    None,
    Unknown,
}

/// see [`Workspace::clone_index`]: (file, index into `FileData::prints`)
#[derive(Default)]
pub struct CloneIndex {
    pub by_body: HashMap<u64, Vec<(FileId, u32)>>,
    pub by_name: HashMap<Box<str>, Vec<(FileId, u32)>>,
}

pub const INTRINSIC_CLASSES: &[&str] = &[
    "class",
    "field",
    "struct",
    "scriptstruct",
    "function",
    "state",
    "enum",
    "const",
    "property",
    "byteproperty",
    "intproperty",
    "boolproperty",
    "floatproperty",
    "objectproperty",
    "classproperty",
    "nameproperty",
    "strproperty",
    "arrayproperty",
    "mapproperty",
    "structproperty",
    "delegateproperty",
    "interfaceproperty",
    "componentproperty",
    "package",
    "textbuffer",
    "linker",
    "linkerload",
    "linkersave",
    "metadata",
    "objectredirector",
    "staticmesh",
    "model",
    "level",
    "levelbase",
    "pendinglevel",
    "polys",
    "netconnection",
    "childconnection",
    "netdriver",
    "channel",
    "actorchannel",
    "controlchannel",
    "filechannel",
    "voicechannel",
    "demonetdriver",
    "demorecconnection",
    "system",
    "shadermap",
    "fracturedstaticmesh",
    "world",
    "lightmaptexture2d",
    "shadowmaptexture2d",
    "client",
    "transbuffer",
    "transactor",
    "shadowmap1d",
    "shadowmap2d",
    "bytecodeserializer",
    "viewport",
];

pub const BUILTIN_TYPES: &[&str] = &[
    "byte", "int", "bool", "float", "string", "name", "pointer", "qword", "double",
];

#[derive(Default)]
struct Tables {
    classes: HashMap<String, FileId>,
    children: HashMap<String, Vec<FileId>>,
    structs: HashMap<String, Vec<(FileId, u32)>>,
    enums: HashMap<String, Vec<(FileId, u32)>>,
    enum_values: HashMap<String, Vec<(FileId, u32, u32)>>,
    consts: HashMap<String, Vec<(FileId, u32)>>,
    /// lower-case file name of every .uci file -> files
    pub(crate) uci: HashMap<String, Vec<FileId>>,
}

pub struct Workspace {
    pub files: Vec<FileData>,
    by_path: HashMap<PathBuf, FileId>,
    tables: Tables,
    dirty: bool,
    cache: Mutex<ParseCache>,
    /// run lint rules on stock UDK packages too (off: they are not ours to fix)
    pub lint_stock: bool,
    /// identifier -> number of files containing it (kept up to date on every upsert)
    ident_files: HashMap<Box<str>, u32>,
    /// identifier -> number of files that read it / write it in code
    read_files: HashMap<Box<str>, u32>,
    write_files: HashMap<Box<str>, u32>,
    shrink_files: HashMap<Box<str>, u32>,
    /// extra preprocessor defines (lower case), e.g. `debug` or `final_release`
    pub defines: Vec<String>,
    /// .ini and .int files next to the source
    pub config: crate::config::ConfigIndex,
    /// compile order of packages from EditPackages / ModEditPackages (lower case -> position);
    /// when two files declare the same class, struct or enum, the compiled package wins
    pub package_rank: HashMap<String, usize>,
    /// bumped on every change to the file set (caches of cross-file facts check it)
    pub(crate) generation: u64,
    pub(crate) summaries: Mutex<crate::summary::SummaryCache>,
    /// literal values per key across the workspace (see `FileData::literals`), by generation
    literal_cache: Mutex<(u64, Arc<HashMap<Box<str>, Vec<(Box<str>, u32)>>>)>,
    clone_cache: Mutex<(u64, Arc<CloneIndex>)>,
}

/// stock UDK packages (shown as library code, not linted by default)
pub const ENGINE_PACKAGES: &[&str] = &[
    "core",
    "engine",
    "gameframework",
    "udkbase",
    "ipdrv",
    "gfxui",
    "gfxuieditor",
    "editor",
    "unrealed",
    "windrv",
    "xaudio2",
    "utgame",
    "utgameframework",
    "utgamecontent",
    "utgameeditor",
    "unrealscripttest",
    "onlinesubsystempc",
    "onlinesubsystemlive",
    "onlinesubsystemsteamworks",
    "onlinesubsystemgamespy",
    "onlinesubsystemgamecenter",
    "onlinesubsystemgamecircle",
    "onlinesubsystemmcp",
];

struct ParseCache {
    map: HashMap<FileId, (u64, Arc<File>, u64)>,
    tick: u64,
}

const CACHE_CAP: usize = 512;

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

fn norm(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().replace('\\', "/").to_ascii_lowercase())
}

impl Workspace {
    pub fn new() -> Self {
        Workspace {
            files: vec![],
            by_path: HashMap::new(),
            tables: Tables::default(),
            dirty: false,
            cache: Mutex::new(ParseCache {
                map: HashMap::new(),
                tick: 0,
            }),
            lint_stock: false,
            ident_files: HashMap::new(),
            read_files: HashMap::new(),
            write_files: HashMap::new(),
            shrink_files: HashMap::new(),
            defines: vec![],
            config: Default::default(),
            package_rank: HashMap::new(),
            generation: 0,
            summaries: Default::default(),
            literal_cache: Mutex::new((u64::MAX, Default::default())),
            clone_cache: Mutex::new((u64::MAX, Default::default())),
        }
    }

    /// file belongs to a stock UDK package
    /// the file sits in an "X-" folder (X-OBSOLETE, X-UNUSED, ...): kept around, never compiled
    pub fn is_excluded(&self, f: FileId) -> bool {
        excluded_path(&self.file(f).path)
    }

    pub fn is_engine_file(&self, f: FileId) -> bool {
        let p = &self.file(f).package;
        ENGINE_PACKAGES.iter().any(|e| e.eq_ignore_ascii_case(p))
    }

    pub fn file_id(&self, path: &Path) -> Option<FileId> {
        self.by_path.get(&norm(path)).copied()
    }

    pub fn file(&self, id: FileId) -> &FileData {
        &self.files[id.0 as usize]
    }

    /// Add or replace a file from an already computed summary (and optionally its fresh parse).
    pub fn upsert(&mut self, mut fd: FileData, parsed: Option<Arc<File>>) -> FileId {
        let key = norm(&fd.path);
        let id = match self.by_path.get(&key) {
            Some(&id) => {
                fd.version = self.files[id.0 as usize].version + 1;
                for i in &self.files[id.0 as usize].idents {
                    if let Some(n) = self.ident_files.get_mut(i) {
                        *n = n.saturating_sub(1);
                    }
                }
                for i in &fd.idents {
                    *self.ident_files.entry(i.clone()).or_default() += 1;
                }
                let old = &self.files[id.0 as usize];
                for (m, list) in [(&mut self.read_files, &old.reads), (&mut self.write_files, &old.writes), (&mut self.shrink_files, &old.shrinks)] {
                    for i in list {
                        if let Some(n) = m.get_mut(i) {
                            *n = n.saturating_sub(1);
                        }
                    }
                }
                for (m, list) in [(&mut self.read_files, &fd.reads), (&mut self.write_files, &fd.writes), (&mut self.shrink_files, &fd.shrinks)] {
                    for i in list {
                        *m.entry(i.clone()).or_default() += 1;
                    }
                }
                self.files[id.0 as usize] = fd;
                id
            }
            None => {
                let id = FileId(self.files.len() as u32);
                for i in &fd.idents {
                    *self.ident_files.entry(i.clone()).or_default() += 1;
                }
                for (m, list) in [(&mut self.read_files, &fd.reads), (&mut self.write_files, &fd.writes), (&mut self.shrink_files, &fd.shrinks)] {
                    for i in list {
                        *m.entry(i.clone()).or_default() += 1;
                    }
                }
                self.files.push(fd);
                self.by_path.insert(key, id);
                id
            }
        };
        if let Some(p) = parsed {
            let v = self.files[id.0 as usize].version;
            let mut c = self.cache.lock().unwrap();
            c.tick += 1;
            let t = c.tick;
            c.map.insert(id, (v, p, t));
        }
        self.dirty = true;
        self.generation += 1;
        id
    }

    /// Replace a file's text (editor change); returns its id.
    pub fn set_text(&mut self, path: &Path, text: Arc<str>) -> FileId {
        let (fd, parsed) = summarize(path.to_path_buf(), text);
        self.upsert(fd, Some(parsed))
    }

    /// Full syntax tree of a file, parsed on demand and cached.
    pub fn parsed(&self, id: FileId) -> Arc<File> {
        let fd = self.file(id);
        {
            let mut c = self.cache.lock().unwrap();
            c.tick += 1;
            let t = c.tick;
            if let Some(e) = c.map.get_mut(&id) {
                if e.0 == fd.version {
                    e.2 = t;
                    return e.1.clone();
                }
            }
        }
        let f = Arc::new(uc_syntax::parser::parse(&fd.text));
        let mut c = self.cache.lock().unwrap();
        if c.map.len() >= CACHE_CAP {
            // evict the least recently used quarter
            let mut v: Vec<(u64, FileId)> = c.map.iter().map(|(k, e)| (e.2, *k)).collect();
            v.sort();
            for (_, k) in v.into_iter().take(CACHE_CAP / 4) {
                c.map.remove(&k);
            }
        }
        c.tick += 1;
        let t = c.tick;
        c.map.insert(id, (fd.version, f.clone(), t));
        f
    }

    /// Rebuild the global lookup tables if any file changed. Cheap (a few ms for 7k files).
    pub fn refresh(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        let mut t = Tables::default();
        // prefer classes outside "X-" (excluded/backup) folders when names collide; the path
        // breaks ties so the result does not depend on the order files were indexed in
        let mut order: Vec<FileId> = (0..self.files.len() as u32).map(FileId).collect();
        order.sort_by_cached_key(|id| {
            let fd = &self.files[id.0 as usize];
            (
                excluded_path(&fd.path),
                self.rank_of(&fd.package),
                fd.path.to_string_lossy().to_ascii_lowercase(),
            )
        });
        for id in order {
            let path = &self.files[id.0 as usize].path;
            if path
                .extension()
                .map(|e| e.eq_ignore_ascii_case("uci"))
                .unwrap_or(false)
            {
                if let Some(n) = path.file_name() {
                    t.uci
                        .entry(n.to_string_lossy().to_ascii_lowercase())
                        .or_default()
                        .push(id);
                }
            }
            let Some(c) = &self.files[id.0 as usize].class else {
                continue;
            };
            if !c.lname.is_empty() {
                t.classes.entry(c.lname.clone()).or_insert(id);
            }
            if let Some(p) = &c.parent {
                t.children.entry(p.clone()).or_default().push(id);
            }
            for (i, s) in c.structs.iter().enumerate() {
                t.structs
                    .entry(s.lname.clone())
                    .or_default()
                    .push((id, i as u32));
            }
            for (i, e) in c.enums.iter().enumerate() {
                t.enums
                    .entry(e.lname.clone())
                    .or_default()
                    .push((id, i as u32));
                for (j, (v, _)) in e.values.iter().enumerate() {
                    t.enum_values
                        .entry(v.to_ascii_lowercase())
                        .or_default()
                        .push((id, i as u32, j as u32));
                }
                // the compiler adds `<PREFIX>_MAX` after the last value
                if let Some((first, _)) = e.values.first() {
                    // the prefix is up to the last or the first underscore (MLT_ALL_TIME -> MLT_MAX)
                    let mut maxes = vec![];
                    if let Some(k) = first.rfind('_') {
                        maxes.push(format!("{}_max", first[..k].to_ascii_lowercase()));
                    }
                    if let Some(k) = first.find('_') {
                        maxes.push(format!("{}_max", first[..k].to_ascii_lowercase()));
                    }
                    maxes.dedup();
                    for max in maxes {
                        t.enum_values.entry(max).or_default().push((
                            id,
                            i as u32,
                            e.values.len() as u32,
                        ));
                    }
                }
            }
            for (i, k) in c.consts.iter().enumerate() {
                t.consts
                    .entry(k.lname.clone())
                    .or_default()
                    .push((id, i as u32));
            }
        }
        // children of duplicate-named classes should hang off the primary only
        for v in t.children.values_mut() {
            v.sort();
            v.dedup();
            v.sort_by_cached_key(|id| self.files[id.0 as usize].path.to_string_lossy().to_ascii_lowercase());
        }
        self.tables = t;
    }

    pub(crate) fn uci_files(&self, lname: &str) -> &[FileId] {
        self.tables
            .uci
            .get(lname)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }
    pub(crate) fn all_uci(&self) -> impl Iterator<Item = FileId> + '_ {
        self.tables.uci.values().flatten().copied()
    }

    // ------------------------------------------------------------------ classes
    pub fn class_file(&self, lname: &str) -> Option<FileId> {
        self.tables.classes.get(lname).copied()
    }
    /// classes that exist only in C++ (no .uc source), e.g. `StaticMesh`, `NetConnection`
    pub fn is_intrinsic_class(lname: &str) -> bool {
        INTRINSIC_CLASSES.contains(&lname)
    }
    pub fn class(&self, lname: &str) -> Option<&ClassSym> {
        self.class_file(lname)
            .and_then(|f| self.file(f).class.as_ref())
    }
    pub fn class_of(&self, f: FileId) -> Option<&ClassSym> {
        self.file(f).class.as_ref()
    }
    pub fn class_names(&self) -> impl Iterator<Item = (&String, &FileId)> {
        self.tables.classes.iter()
    }
    pub fn children(&self, lname: &str) -> &[FileId] {
        self.tables
            .children
            .get(lname)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }
    /// all transitive subclasses
    pub fn descendants(&self, lname: &str) -> Vec<FileId> {
        let mut out = vec![];
        let mut seen = std::collections::HashSet::new();
        let mut stack = vec![lname.to_string()];
        while let Some(c) = stack.pop() {
            for &ch in self.children(&c) {
                if let Some(cs) = self.class_of(ch) {
                    if self.class_file(&cs.lname) == Some(ch) && seen.insert(ch) {
                        out.push(ch);
                        stack.push(cs.lname.clone());
                    }
                }
            }
        }
        out
    }
    /// the class and its ancestors, nearest first
    pub fn chain(&self, lname: &str) -> Vec<FileId> {
        let mut out = vec![];
        let mut cur = self.class_file(lname);
        while let Some(f) = cur {
            if out.contains(&f) {
                break;
            }
            out.push(f);
            cur = self
                .class_of(f)
                .and_then(|c| c.parent.as_deref())
                .and_then(|p| self.class_file(p));
        }
        out
    }
    pub fn is_subclass(&self, lname: &str, of: &str) -> bool {
        self.chain(lname)
            .iter()
            .any(|&f| self.class_of(f).map(|c| c.lname == of).unwrap_or(false))
    }

    // ------------------------------------------------------------------ members
    pub fn find_var(&self, class: &str, lname: &str) -> Option<(FileId, usize)> {
        for f in self.chain(class) {
            if let Some(i) = self.class_of(f).and_then(|c| c.var(lname)) {
                return Some((f, i));
            }
        }
        None
    }
    pub fn find_const(&self, class: &str, lname: &str) -> Option<(FileId, usize)> {
        for f in self.chain(class) {
            if let Some(i) = self.class_of(f).and_then(|c| c.konst(lname)) {
                return Some((f, i));
            }
        }
        None
    }
    /// global const fallback (consts are visible across classes through dependson)
    pub fn any_const(&self, lname: &str) -> Option<(FileId, u32)> {
        self.tables
            .consts
            .get(lname)
            .and_then(|v| v.first().copied())
    }
    pub fn find_state(&self, class: &str, lname: &str) -> Option<(FileId, usize)> {
        for f in self.chain(class) {
            if let Some(i) = self.class_of(f).and_then(|c| c.state(lname)) {
                return Some((f, i));
            }
        }
        None
    }
    /// state parent as declared nearest in the chain (`state Foo extends Bar`)
    fn state_parent(&self, class: &str, state: &str) -> Option<String> {
        for f in self.chain(class) {
            if let Some(c) = self.class_of(f) {
                if let Some(i) = c.state(state) {
                    if let Some(p) = &c.states[i].parent {
                        return Some(p.clone());
                    }
                }
            }
        }
        None
    }
    /// Function dispatch from `class` in `state` (UnrealScript rules: state version first,
    /// then the state's parent state, then the global function).
    pub fn find_func(
        &self,
        class: &str,
        state: Option<&str>,
        lname: &str,
    ) -> Option<(FileId, usize)> {
        self.find_func_depth(class, state, lname, 0)
    }
    fn find_func_depth(
        &self,
        class: &str,
        state: Option<&str>,
        lname: &str,
        depth: u32,
    ) -> Option<(FileId, usize)> {
        if depth > 16 {
            return None;
        }
        for f in self.chain(class) {
            if let Some(i) = self.class_of(f).and_then(|c| c.func(state, lname)) {
                return Some((f, i));
            }
        }
        if let Some(s) = state {
            if let Some(p) = self.state_parent(class, s) {
                return self.find_func_depth(class, Some(&p), lname, depth + 1);
            }
            return self.find_func_depth(class, None, lname, depth + 1);
        }
        None
    }
    /// target of `Super.Name(...)` / `Super(Explicit).Name(...)` written in `class`/`state`
    pub fn super_func(
        &self,
        class: &str,
        state: Option<&str>,
        explicit: Option<&str>,
        lname: &str,
    ) -> Option<(FileId, usize)> {
        let parent = self.class(class).and_then(|c| c.parent.clone());
        if let Some(x) = explicit {
            let xl = x.to_ascii_lowercase();
            if self
                .chain(class)
                .iter()
                .any(|&f| self.class_of(f).map(|c| c.lname == xl).unwrap_or(false))
            {
                return self
                    .find_func(&xl, state, lname)
                    .or_else(|| self.find_func(&xl, None, lname));
            }
            // Super(StateName): the named state's version, from the parent class
            return parent.and_then(|p| self.find_func(&p, Some(&xl), lname));
        }
        if let Some(s) = state {
            let own = self
                .class(class)
                .and_then(|c| c.state(s).and_then(|i| c.states[i].parent.clone()));
            if let Some(sp) = own {
                return self.find_func(class, Some(&sp), lname);
            }
            return parent.and_then(|p| self.find_func(&p, Some(s), lname));
        }
        parent.and_then(|p| self.find_func(&p, None, lname))
    }
    /// the function this one overrides (same key one level up)
    pub fn overridden(&self, f: FileId, idx: usize) -> Option<(FileId, usize)> {
        let c = self.class_of(f)?;
        let fs = &c.funcs[idx];
        let parent = c.parent.clone()?;
        match &fs.state {
            Some(s) => self.find_func(&parent, Some(s), &fs.lname),
            None => self.find_func(&parent, None, &fs.lname),
        }
    }
    /// functions in subclasses that override this one directly or indirectly
    pub fn overriders(&self, f: FileId, idx: usize) -> Vec<(FileId, usize)> {
        let Some(c) = self.class_of(f) else {
            return vec![];
        };
        let fs = &c.funcs[idx];
        let mut out = vec![];
        for d in self.descendants(&c.lname) {
            if let Some(dc) = self.class_of(d) {
                if let Some(i) = dc.func(fs.state.as_deref(), &fs.lname) {
                    out.push((d, i));
                }
            }
        }
        out
    }

    /// install the .ini/.int index and take the package compile order from it
    pub fn set_config(&mut self, cfg: crate::config::ConfigIndex) {
        let mut rank = HashMap::new();
        if let Some(es) = cfg.sections.get("unrealed.editorengine") {
            for e in es {
                let k = crate::config::key_base(&e.key);
                if (k == "editpackages" || k == "modeditpackages")
                    && !e.key.trim_start().starts_with('-')
                {
                    let n = rank.len();
                    rank.entry(e.value.trim().to_ascii_lowercase()).or_insert(n);
                }
            }
        }
        self.config = cfg;
        if rank != self.package_rank {
            self.package_rank = rank;
            self.dirty = true;
        self.generation += 1;
            self.refresh();
        }
    }

    /// position of a package in the compile order; packages not compiled come last
    pub fn rank_of(&self, package: &str) -> usize {
        if self.package_rank.is_empty() {
            return 0;
        }
        self.package_rank
            .get(&package.to_ascii_lowercase())
            .copied()
            .unwrap_or(usize::MAX)
    }

    /// of several declarations, the one in `class`'s own package, else the first (compile order)
    fn pick<T: Copy>(&self, class: &str, v: &[(FileId, T)]) -> Option<(FileId, T)> {
        if v.len() <= 1 {
            return v.first().copied();
        }
        let pkg = self.class_file(class).map(|f| self.files[f.0 as usize].package.as_str());
        v.iter()
            .find(|(f, _)| pkg.is_some_and(|p| self.files[f.0 as usize].package.eq_ignore_ascii_case(p)))
            .or_else(|| v.first())
            .copied()
    }

    // ------------------------------------------------------------------ types
    pub fn find_struct(&self, class: &str, lname: &str) -> Option<(FileId, u32)> {
        for f in self.chain(class) {
            if let Some(i) = self
                .class_of(f)
                .and_then(|c| c.structs.iter().position(|s| s.lname == lname))
            {
                return Some((f, i as u32));
            }
        }
        self.tables
            .structs
            .get(lname)
            .and_then(|v| self.pick(class, v))
    }
    pub fn find_enum(&self, class: &str, lname: &str) -> Option<(FileId, u32)> {
        for f in self.chain(class) {
            if let Some(i) = self
                .class_of(f)
                .and_then(|c| c.enums.iter().position(|s| s.lname == lname))
            {
                return Some((f, i as u32));
            }
        }
        self.tables
            .enums
            .get(lname)
            .and_then(|v| self.pick(class, v))
    }
    pub fn find_enum_value(&self, class: &str, lname: &str) -> Option<(FileId, u32, u32)> {
        let v = self.tables.enum_values.get(lname)?;
        if v.len() == 1 {
            return v.first().copied();
        }
        // prefer an enum declared in the class chain
        let chain = self.chain(class);
        let pkg = self.class_file(class).map(|f| self.files[f.0 as usize].package.as_str());
        v.iter()
            .find(|(f, _, _)| chain.contains(f))
            .or_else(|| {
                v.iter().find(|(f, _, _)| pkg.is_some_and(|p| self.files[f.0 as usize].package.eq_ignore_ascii_case(p)))
            })
            .or_else(|| v.first())
            .copied()
    }
    pub fn struct_sym(&self, f: FileId, i: u32) -> &StructSym {
        &self.class_of(f).unwrap().structs[i as usize]
    }
    pub fn enum_sym(&self, f: FileId, i: u32) -> &EnumSym {
        &self.class_of(f).unwrap().enums[i as usize]
    }
    /// field of a struct, following `struct A extends B`
    pub fn find_field(&self, f: FileId, i: u32, lname: &str) -> Option<(FileId, u32, usize)> {
        let (mut f, mut i) = (f, i);
        for _ in 0..16 {
            let s = self.struct_sym(f, i);
            if let Some(k) = s.fields.iter().position(|v| v.lname == lname) {
                return Some((f, i, k));
            }
            let p = s.parent.clone()?;
            let owner = self
                .class_of(f)
                .map(|c| c.lname.clone())
                .unwrap_or_default();
            let (nf, ni) = self.find_struct(&owner, &p)?;
            f = nf;
            i = ni;
        }
        None
    }

    /// Resolve a declared type in the context of `class`.
    pub fn resolve_type(&self, class: &str, t: &uc_syntax::ast::TypeRef) -> Ty {
        use uc_syntax::ast::TypeRef as T;
        match t {
            T::Named { name, package } => {
                let n = name.lower();
                match n.as_str() {
                    "byte" => return Ty::Byte,
                    "int" => return Ty::Int,
                    "bool" => return Ty::Bool,
                    "float" => return Ty::Float,
                    "string" => return Ty::Str,
                    "name" => return Ty::Name,
                    _ => {}
                }
                if let Some(p) = package {
                    let pl = p.lower();
                    if self.class(&pl).is_some() {
                        if let Some(c) = self.class(&pl) {
                            if let Some(i) = c.structs.iter().position(|s| s.lname == n) {
                                return Ty::Struct(self.class_file(&pl).unwrap(), i as u32);
                            }
                            if let Some(i) = c.enums.iter().position(|s| s.lname == n) {
                                return Ty::Enum(self.class_file(&pl).unwrap(), i as u32);
                            }
                        }
                    }
                }
                if let Some((f, i)) = self.find_struct(class, &n) {
                    return Ty::Struct(f, i);
                }
                if let Some((f, i)) = self.find_enum(class, &n) {
                    return Ty::Enum(f, i);
                }
                if self.class(&n).is_some() {
                    return Ty::Object(n);
                }
                Ty::Unknown
            }
            T::Array { inner, .. } => Ty::Array(Box::new(self.resolve_type(class, inner))),
            T::Class { meta, .. } => Ty::Class(Some(
                meta.as_ref()
                    .map(|m| m.lower())
                    .unwrap_or_else(|| "object".into()),
            )),
            T::Delegate { func, .. } => Ty::Delegate(func.lower()),
            T::Map { .. } => Ty::Unknown,
            T::InlineEnum(e) => self
                .find_enum(class, &e.name.lower())
                .map(|(f, i)| Ty::Enum(f, i))
                .unwrap_or(Ty::Unknown),
            T::InlineStruct(s) => self
                .find_struct(class, &s.name.lower())
                .map(|(f, i)| Ty::Struct(f, i))
                .unwrap_or(Ty::Unknown),
        }
    }

    pub fn ty_name(&self, t: &Ty) -> String {
        match t {
            Ty::Byte => "byte".into(),
            Ty::Int => "int".into(),
            Ty::Bool => "bool".into(),
            Ty::Float => "float".into(),
            Ty::Str => "string".into(),
            Ty::Name => "name".into(),
            Ty::Object(c) => self
                .class(c)
                .map(|c| c.name.clone())
                .unwrap_or_else(|| c.clone()),
            Ty::Class(m) => format!(
                "class<{}>",
                m.as_deref()
                    .and_then(|m| self.class(m))
                    .map(|c| c.name.as_str())
                    .unwrap_or("Object")
            ),
            Ty::Struct(f, i) => self.struct_sym(*f, *i).name.clone(),
            Ty::Enum(f, i) => self.enum_sym(*f, *i).name.clone(),
            Ty::Array(t) => format!("array<{}>", self.ty_name(t)),
            Ty::Delegate(d) => format!("delegate<{}>", d),
            Ty::None => "none".into(),
            Ty::Unknown => "?".into(),
        }
    }

    /// how many files read / write the (lower-case) identifier in code (outside excluded
    /// X- folders is not distinguished: an obsolete reader still counts)
    pub fn read_file_count(&self, lname: &str) -> u32 {
        self.read_files.get(lname).copied().unwrap_or(0)
    }
    pub fn write_file_count(&self, lname: &str) -> u32 {
        self.write_files.get(lname).copied().unwrap_or(0)
    }
    /// function fingerprints grouped by normalised body and by name (see `FuncPrint`)
    pub fn clone_index(&self) -> Arc<CloneIndex> {
        let mut c = self.clone_cache.lock().unwrap();
        if c.0 != self.generation {
            let mut ix = CloneIndex::default();
            for (fi, f) in self.files.iter().enumerate() {
                for (pi, p) in f.prints.iter().enumerate() {
                    let at = (FileId(fi as u32), pi as u32);
                    ix.by_body.entry(p.norm_hash).or_default().push(at);
                    ix.by_name.entry(p.lname.clone()).or_default().push(at);
                }
            }
            *c = (self.generation, Arc::new(ix));
        }
        c.1.clone()
    }

    /// literal values written at `key` anywhere in the workspace (`callee#argindex` or `=var`),
    /// most used first, with their counts; literals keep their quotes
    pub fn literal_values(&self, key: &str) -> Vec<(Box<str>, u32)> {
        let map = {
            let mut c = self.literal_cache.lock().unwrap();
            if c.0 != self.generation {
                let mut m: HashMap<Box<str>, HashMap<Box<str>, u32>> = HashMap::new();
                for f in &self.files {
                    for (k, v) in &f.literals {
                        *m.entry(k.clone()).or_default().entry(v.clone()).or_default() += 1;
                    }
                }
                let m = m
                    .into_iter()
                    .map(|(k, v)| {
                        let mut v: Vec<_> = v.into_iter().collect();
                        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                        (k, v)
                    })
                    .collect();
                *c = (self.generation, Arc::new(m));
            }
            c.1.clone()
        };
        map.get(key).cloned().unwrap_or_default()
    }

    /// how many files shrink or replace the (lower-case) array (see `FileData::shrinks`)
    pub fn shrink_file_count(&self, lname: &str) -> u32 {
        self.shrink_files.get(lname).copied().unwrap_or(0)
    }

    /// how many files contain the (lower-case) identifier
    pub fn ident_file_count(&self, lname: &str) -> u32 {
        self.ident_files.get(lname).copied().unwrap_or(0)
    }

    /// files whose identifier set contains `lname` (candidates for a reference search)
    pub fn files_mentioning(&self, lname: &str) -> Vec<FileId> {
        (0..self.files.len() as u32)
            .map(FileId)
            .filter(|f| {
                self.file(*f)
                    .idents
                    .binary_search_by(|x| (**x).cmp(lname))
                    .is_ok()
            })
            .collect()
    }
}

/// a path inside an "X-" folder (excluded or backup code)
pub fn excluded_path(p: &std::path::Path) -> bool {
    p.components().any(|c| {
        let c = c.as_os_str().to_string_lossy();
        c.starts_with("X-") || c.starts_with("x-")
    })
}
