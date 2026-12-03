// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The studio's own Guile runtime.
//!
//! vindauga is configured by a Scheme program, not by another process: this
//! module starts libguile, evaluates the settings file and reads the alist
//! `(vindauga config)` produces.  The boundary has three rules:
//!
//! 1. A [`Guile`] handle is created once, on the main thread, and never moved.
//! 2. Every `SCM` that survives more than one C call is rooted with
//!    `scm_gc_protect_object`; values become owned Rust data immediately.
//! 3. A Scheme exception is caught at the boundary and becomes a Rust
//!    `Result`; it never unwinds through GTK.
//!
//! The FFI declarations live in `guile/sys.rs`, behind safe functions.  This
//! module uses no unsafe blocks except the two `extern "C"` callbacks Guile
//! calls back into, so the C ABI stays in one reviewable place.

mod sys;

use std::cell::Cell;
use std::ffi::CString;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuileError {
    Initialization(String),
    Evaluation(String),
}

impl std::fmt::Display for GuileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GuileError::Initialization(message) | GuileError::Evaluation(message) => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for GuileError {}

static INITIALIZED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One Scheme value as owned Rust data.
///
/// Nothing in this type borrows from Guile: a settings file is walked once and
/// then dropped, so a reload cannot hold a pointer into a collected heap.
#[derive(Debug, Clone, PartialEq)]
pub enum SchemeValue {
    Bool(bool),
    Integer(i64),
    Number(f64),
    Text(String),
    Symbol(String),
    List(Vec<SchemeValue>),
    Alist(Vec<(String, SchemeValue)>),
    /// A vector, procedure, port or anything else the settings file has no
    /// business handing over.
    Other,
}

impl SchemeValue {
    /// What this value is, for an error message.
    pub fn kind(&self) -> &'static str {
        match self {
            SchemeValue::Bool(_) => "a boolean",
            SchemeValue::Integer(_) | SchemeValue::Number(_) => "a number",
            SchemeValue::Text(_) => "a string",
            SchemeValue::Symbol(_) => "a symbol",
            SchemeValue::List(_) => "a list",
            SchemeValue::Alist(_) => "an alist",
            SchemeValue::Other => "an unsupported value",
        }
    }
}

/// A protected Scheme object.  `scm_gc_protect_object` keeps it alive until this
/// value is dropped, even when no Rust reference to it remains.
struct Root {
    value: sys::Scm,
}

impl Root {
    fn new(value: sys::Scm) -> Self {
        sys::protect(value);

        Self { value }
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        sys::unprotect(self.value);
    }
}

struct BodyContext<'a> {
    body: &'a mut dyn FnMut() -> sys::Scm,
}

struct HandlerContext {
    failed: bool,
    false_value: sys::Scm,
    describe: sys::Scm,
    message: Cell<Option<String>>,
}

unsafe extern "C" fn catch_body(data: *mut libc::c_void) -> sys::Scm {
    // SAFETY: `data` is the `BodyContext` this call passed to
    // `scm_internal_catch`, which lives for the duration of the call.
    let context = unsafe { &mut *(data as *mut BodyContext<'_>) };

    (context.body)()
}

unsafe extern "C" fn catch_handler(
    data: *mut libc::c_void,
    _tag: sys::Scm,
    args: sys::Scm,
) -> sys::Scm {
    // SAFETY: as above: `data` is the `HandlerContext` of this catch call.
    let context = unsafe { &mut *(data as *mut HandlerContext) };

    context.failed = true;

    // A caught exception is only useful if the reason survives.  `describe`
    // writes the handler's argument list, so a malformed settings file is
    // reported with the offending form rather than "it raised".
    let displayed = sys::call_1(context.describe, args);

    context.message.set(sys::text(displayed));

    context.false_value
}

/// The Guile runtime is global and thread-affine.  A handle is deliberately
/// neither `Send` nor `Sync`; call it from the thread that initialized it.
pub struct Guile {
    true_value: sys::Scm,
    false_value: sys::Scm,
    describe: Root,
    symbol_predicate: Root,
    _thread_bound: PhantomData<*mut ()>,
}

impl Guile {
    /// Start Guile on this thread and put `load_paths` first on `%load-path`.
    ///
    /// Calling this twice in one process is a Guile-level error, so the second
    /// call answers an error instead of initializing the runtime again.
    pub fn init(load_paths: &[PathBuf]) -> Result<Self, GuileError> {
        if INITIALIZED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err(GuileError::Initialization(
                "Guile was already initialized in this process".to_owned(),
            ));
        }

        sys::init();

        let true_value = eval_raw("#t")?;
        let false_value = eval_raw("#f")?;
        let describe = Root::new(eval_raw(
            "(lambda (args)
               (with-output-to-string
                 (lambda ()
                   ;; `(error message)' arrives as (#f \"~A\" (message) #f).  The
                   ;; message a settings file wrote is worth more than the shape
                   ;; it arrived in, so it is unwrapped when it is exactly that.
                   (if (and (list? args)
                            (= (length args) 4)
                            (equal? (cadr args) \"~A\")
                            (pair? (caddr args))
                            (null? (cdr (caddr args)))
                            (string? (car (caddr args))))
                       (display (car (caddr args)))
                       (write args)))))",
        )?);
        let symbol_predicate = Root::new(eval_raw("(lambda (value) (symbol? value))")?);

        let runtime = Self {
            true_value,
            false_value,
            describe,
            symbol_predicate,
            _thread_bound: PhantomData,
        };

        // The language is read as source every time, so the module it lives in
        // needs no compiled copy: Guile's auto-compiler would otherwise write
        // one under `~/.cache/guile` and announce it on stderr the first time a
        // fresh install runs.  A settings language that is a few hundred lines
        // is not worth a cache that can go stale.
        runtime.eval("(set! %load-should-auto-compile #f)")?;

        if !load_paths.is_empty() {
            let literals: Vec<String> = load_paths
                .iter()
                .filter_map(|path| path.to_str())
                .map(scheme_string_literal)
                .collect();

            if !literals.is_empty() {
                runtime.eval(&format!(
                    "(set! %load-path (append (list {}) %load-path))",
                    literals.join(" ")
                ))?;
            }
        }

        Ok(runtime)
    }

    /// Evaluate Scheme source, turning an exception into an error.
    pub fn eval(&self, source: &str) -> Result<(), GuileError> {
        let source = CString::new(source)
            .map_err(|_| GuileError::Evaluation("Scheme source contains a NUL byte".to_owned()))?;

        self.catch(|| Ok(sys::eval(&source))).map(|_| ())
    }

    /// Evaluate one settings file.
    ///
    /// The source is read here and evaluated, rather than handed to Scheme's
    /// `load`: `load` keeps a compiled copy per path in `~/.cache/guile` and
    /// decides whether it is fresh from a one-second timestamp, so two saves in
    /// the same second can read yesterday's settings.  A configuration file is
    /// small, and compiling it again on every save is the cheaper mistake.
    pub fn load(&self, config: &Path) -> Result<(), GuileError> {
        let source = std::fs::read_to_string(config).map_err(|error| {
            GuileError::Evaluation(format!("could not read {}: {error}", config.display()))
        })?;

        self.eval(&source)
    }

    /// The settings the loaded configuration describes, as the alist
    /// `(vindauga config)` builds.  The caller turns it into
    /// [`crate::Settings`].
    pub fn settings(&self) -> Result<SchemeValue, GuileError> {
        let value = self.catch(|| {
            let procedure = sys::public_ref(c"vindauga config", c"vindauga-settings");

            Ok(sys::call_0(procedure))
        })?;
        let _root = Root::new(value);

        self.value(value)
    }

    /// Ask `(vindauga config)` to forget what the last settings file produced.
    ///
    /// The module remembers the settings of the file it last read, so a save
    /// that removes the `(vindauga!)` call would otherwise keep a configuration
    /// that is no longer written down anywhere.  Reading a file starts here.
    pub fn reset_settings(&self) -> Result<(), GuileError> {
        self.eval("(use-modules (vindauga config)) (vindauga-reset!)")
    }

    fn catch(
        &self,
        mut body: impl FnMut() -> Result<sys::Scm, GuileError>,
    ) -> Result<sys::Scm, GuileError> {
        let mut body_error = None;
        let mut body_function = || match body() {
            Ok(value) => value,
            Err(error) => {
                body_error = Some(error);
                self.false_value
            }
        };
        let mut body_context = BodyContext {
            body: &mut body_function,
        };
        let mut handler_context = HandlerContext {
            failed: false,
            false_value: self.false_value,
            describe: self.describe.value,
            message: Cell::new(None),
        };

        let value = sys::internal_catch(
            self.true_value,
            catch_body,
            (&mut body_context as *mut BodyContext<'_>).cast(),
            catch_handler,
            (&mut handler_context as *mut HandlerContext).cast(),
        );

        if let Some(error) = body_error {
            Err(error)
        } else if handler_context.failed {
            let detail = handler_context.message.take();
            let message = detail
                .filter(|detail| !detail.trim().is_empty())
                .map(|detail| format!("Scheme raised an exception: {detail}"))
                .unwrap_or_else(|| "Scheme raised an exception".to_owned());

            Err(GuileError::Evaluation(message))
        } else {
            Ok(value)
        }
    }

    fn text(&self, value: sys::Scm) -> Result<String, GuileError> {
        sys::text(value).ok_or_else(|| {
            GuileError::Evaluation("Scheme string could not be encoded as UTF-8".to_owned())
        })
    }

    fn symbol_text(&self, value: sys::Scm) -> Result<String, GuileError> {
        let string = self.catch(|| Ok(sys::symbol_to_string(value)))?;

        self.text(string)
    }

    /// One SCM value as owned Rust data.  The walk is bounded, because a
    /// settings file is user input and a circular structure would otherwise
    /// hang the studio.
    fn value(&self, value: sys::Scm) -> Result<SchemeValue, GuileError> {
        if sys::is_bool(value) {
            return Ok(SchemeValue::Bool(value != self.false_value));
        }

        if sys::is_exact_integer(value) {
            return Ok(SchemeValue::Integer(sys::to_int64(value)));
        }

        if sys::is_number(value) {
            return Ok(SchemeValue::Number(sys::to_double(value)));
        }

        if sys::is_string(value) {
            return Ok(SchemeValue::Text(self.text(value)?));
        }

        let is_symbol = self.catch(|| Ok(sys::call_1(self.symbol_predicate.value, value)))?;

        if is_symbol != self.false_value {
            return Ok(SchemeValue::Symbol(self.symbol_text(value)?));
        }

        if value.is_null() {
            return Ok(SchemeValue::List(Vec::new()));
        }

        if sys::is_pair(value) {
            let first = sys::car(value);
            let first_is_pair = sys::is_pair(first);
            let first_is_symbol = if first_is_pair {
                let symbol =
                    self.catch(|| Ok(sys::call_1(self.symbol_predicate.value, sys::car(first))))?;

                symbol != self.false_value
            } else {
                false
            };

            // A list whose first element is a keyed pair is an alist.  A list of
            // paths does not start that way, so the two shapes stay
            // distinguishable without a marker.
            if first_is_symbol {
                return self.alist(value).map(SchemeValue::Alist);
            }

            let mut items = Vec::new();
            let mut cursor = value;
            let mut seen = 0usize;

            while sys::is_pair(cursor) {
                items.push(self.value(sys::car(cursor))?);
                cursor = sys::cdr(cursor);
                seen += 1;

                if seen > 4096 {
                    return Err(GuileError::Evaluation(
                        "Scheme list is longer than the bridge allows".to_owned(),
                    ));
                }
            }

            return Ok(SchemeValue::List(items));
        }

        Ok(SchemeValue::Other)
    }

    fn alist(&self, alist: sys::Scm) -> Result<Vec<(String, SchemeValue)>, GuileError> {
        let mut values = Vec::new();
        let mut cursor = alist;
        let mut seen = 0usize;

        while sys::is_pair(cursor) {
            let entry = sys::car(cursor);

            if sys::is_pair(entry) {
                let key = sys::car(entry);
                let value = sys::cdr(entry);

                values.push((self.symbol_text(key)?, self.value(value)?));
            }

            cursor = sys::cdr(cursor);
            seen += 1;

            if seen > 4096 {
                return Err(GuileError::Evaluation(
                    "Scheme alist is longer than the bridge allows".to_owned(),
                ));
            }
        }

        Ok(values)
    }
}

fn eval_raw(code: &str) -> Result<sys::Scm, GuileError> {
    let code = CString::new(code)
        .map_err(|_| GuileError::Evaluation("Scheme source contains a NUL byte".to_owned()))?;
    let value = sys::eval(&code);

    if value.is_null() {
        Err(GuileError::Evaluation(
            "Scheme evaluator returned no value".to_owned(),
        ))
    } else {
        Ok(value)
    }
}

/// `value` as a double-quoted Scheme string literal: the one escape hatch used
/// for paths, which may contain quotes or backslashes.
pub fn scheme_string_literal(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);

    escaped.push('"');

    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            other => escaped.push(other),
        }
    }

    escaped.push('"');

    escaped
}

#[cfg(test)]
mod tests {
    use super::{SchemeValue, scheme_string_literal};

    #[test]
    fn literals_are_escaped() {
        assert_eq!(scheme_string_literal("a\"b"), "\"a\\\"b\"");
        assert_eq!(scheme_string_literal("a\\b"), "\"a\\\\b\"");
    }

    #[test]
    fn a_value_says_what_it_is() {
        assert_eq!(SchemeValue::Bool(true).kind(), "a boolean");
        assert_eq!(SchemeValue::List(Vec::new()).kind(), "a list");
    }
}
