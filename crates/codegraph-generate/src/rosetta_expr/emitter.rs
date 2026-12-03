use codegraph_naming::{escape_rust_keyword, to_pascal_case, to_snake_case};

use super::ExprContext;
use super::error::TranspileError;
use super::helpers::{
    chain_parts, date_time_gap, kind_for, kind_name, optional_field_error, optional_receiver_error,
    reduce_gap, root_symbol, string_literal, wrap_operand, wraps_as_operand,
};
use phero_ir::rune::{
    Binary, Conditional, Exists, FeatureCall, Functional, Join, RuneExpr, Switch, SwitchGuard,
    SymbolReference,
};

/// One lambda binding frame (innermost frame last in the stack).
pub(super) struct Frame {
    /// Parameter names (snake_case, keyword-escaped) matchable by bare
    /// symbol references.
    pub(super) params: Vec<String>,
    /// What the implicit variable `item` binds to. `Some` for the
    /// implicit-parameter form (`filter [...]` binds the element) and for
    /// `then` bodies (binds the argument fragment); `None` under explicit
    /// parameters, where the implicit variable is shadowed.
    pub(super) implicit: Option<String>,
}

pub(super) struct Emitter<'a> {
    pub(super) ctx: &'a ExprContext<'a>,
    pub(super) frames: Vec<Frame>,
}

impl Emitter<'_> {
    /// Core emitter. `allow_optional_root` sanctions a bare optional-field
    /// reference — set ONLY for exists/absent/default/only-exists arguments
    /// (the sanctioned ways to touch optionals). `bool_position` threads
    /// the boolean-position context (issue #283, module docs): it changes
    /// behavior only at `Conditional`/`Switch`.
    pub(super) fn emit(
        &mut self,
        expr: &RuneExpr,
        allow_optional_root: bool,
        bool_position: bool,
    ) -> Result<String, TranspileError> {
        match expr {
            RuneExpr::Boolean(value) => Ok(if *value { "true" } else { "false" }.to_string()),
            RuneExpr::String(value) => Ok(string_literal(value)),
            // Rosetta keeps the source text of numeric literals — emit
            // verbatim. Trailing-dot BigDecimal text (`5.`) is valid Rosetta
            // but not valid Rust; see the module docs.
            RuneExpr::Number(text) | RuneExpr::Int(text) => Ok(text.clone()),
            RuneExpr::List(elements) => {
                let mut parts = Vec::with_capacity(elements.len());
                for element in elements {
                    parts.push(self.emit(element, false, false)?);
                }
                Ok(format!("vec![{}]", parts.join(", ")))
            }
            RuneExpr::SymbolReference(symbol) => {
                self.emit_symbol_reference(symbol, allow_optional_root)
            }
            RuneExpr::ImplicitVariable => self.implicit_binding(),
            RuneExpr::FeatureCall(call) | RuneExpr::DeepFeatureCall(call) => {
                self.emit_feature_call(kind_name(expr), call)
            }
            // A Binary node is position-transparent: comparisons and
            // arithmetic are already bool/value-shaped by construction.
            // Only the OPERAND position depends on the op (and/or).
            RuneExpr::Binary(binary) => self.emit_binary(binary),
            RuneExpr::Exists(exists) => self.emit_exists(exists),
            RuneExpr::Absent(argument) => {
                if let Some(frag) = self.emit_chain_exists(argument, true)? {
                    return Ok(frag);
                }
                Ok(format!("{}.is_none()", self.emit(argument, true, true)?))
            }
            // SEMANTIC GAP: `.first()` does not enforce Rosetta's uniqueness
            // contract (module docs).
            RuneExpr::OnlyElement(argument) => {
                Ok(format!("{}.first()", self.emit(argument, false, false)?))
            }
            RuneExpr::Count(argument) => {
                if !self.is_collection(argument) {
                    return Err(TranspileError::new(
                        "Count",
                        "count requires a collection field",
                    ));
                }
                Ok(format!("{}.len()", self.emit(argument, false, false)?))
            }
            RuneExpr::Flatten(argument) => Ok(format!(
                "{}.iter().flatten().collect::<Vec<_>>()",
                self.emit(argument, false, false)?
            )),
            RuneExpr::Distinct(argument) => Ok(format!(
                "{}.iter().collect::<std::collections::BTreeSet<_>>()",
                self.emit(argument, false, false)?
            )),
            RuneExpr::Reverse(argument) => Ok(format!(
                "{}.iter().rev().collect::<Vec<_>>()",
                self.emit(argument, false, false)?
            )),
            RuneExpr::First(argument) => {
                Ok(format!("{}.first()", self.emit(argument, false, false)?))
            }
            RuneExpr::Last(argument) => {
                Ok(format!("{}.last()", self.emit(argument, false, false)?))
            }
            RuneExpr::Sum(argument) => self.emit_aggregate(argument, false, "sum"),
            RuneExpr::Min(functional) => {
                self.emit_aggregate(&functional.argument, functional.function.is_some(), "min")
            }
            RuneExpr::Max(functional) => {
                self.emit_aggregate(&functional.argument, functional.function.is_some(), "max")
            }
            RuneExpr::Join(join) => self.emit_join(join),
            RuneExpr::Switch(switch) => self.emit_switch(switch, bool_position),
            RuneExpr::Conditional(conditional) => self.emit_conditional(conditional, bool_position),
            RuneExpr::ToString(argument) => self.emit_cast(argument, ".to_string()"),
            RuneExpr::ToNumber(argument) => self.emit_cast(argument, ".parse::<f64>().ok()"),
            RuneExpr::ToInt(argument) => self.emit_cast(argument, ".parse::<i64>().ok()"),
            RuneExpr::ToDate(_)
            | RuneExpr::ToDateTime(_)
            | RuneExpr::ToZonedDateTime(_)
            | RuneExpr::ToTime(_) => {
                let kind = kind_name(expr);
                Err(TranspileError::new(kind, date_time_gap(kind)))
            }
            RuneExpr::ToEnum(_) => Err(TranspileError::new(
                "ToEnum",
                "to-enum needs codelist knowledge not carried by ExprContext (documented gap)",
            )),
            RuneExpr::Filter(functional) => self.emit_functional(functional, "filter"),
            RuneExpr::Map(functional) => self.emit_functional(functional, "map"),
            RuneExpr::Reduce(_) => Err(TranspileError::new("Reduce", reduce_gap())),
            RuneExpr::Sort(_) => Err(TranspileError::new(
                "Sort",
                "sort has no std expression form (sort_by needs statement form; documented gap)",
            )),
            RuneExpr::Then(functional) => self.emit_then(functional),
            RuneExpr::WithMeta(with_meta) => Ok(format!(
                "{} /* meta dropped */",
                self.emit(&with_meta.argument, false, false)?
            )),
            RuneExpr::OnlyExists(only) => self.emit_only_exists(&only.args),
            RuneExpr::As(_) => Err(TranspileError::new(
                "As",
                "type-system cast 'as' needs type knowledge (documented stub)",
            )),
            RuneExpr::AsKey(_) => Err(TranspileError::new(
                "AsKey",
                "map-key semantics are out of scope (documented stub)",
            )),
            RuneExpr::OneOf(_) => Err(TranspileError::new(
                "OneOf",
                "choice-variant membership needs enum/choice knowledge (variant representation deferred)",
            )),
            RuneExpr::Choice(_) => Err(TranspileError::new(
                "Choice",
                "choice-variant representation is deferred (documented stub)",
            )),
            RuneExpr::Constructor(_) => Err(TranspileError::new(
                "Constructor",
                "constructor lowering needs DTO struct knowledge (documented stub)",
            )),
        }
    }

    /// `receiver -> feature`: an enum-namespace receiver lowers to the
    /// qualified variant literal; otherwise a field access on the
    /// transpiled receiver.
    fn emit_feature_call(
        &mut self,
        call: &str,
        payload: &FeatureCall,
    ) -> Result<String, TranspileError> {
        let Some(feature) = payload.feature.as_deref() else {
            return Err(TranspileError::new(
                call,
                "bare '->' projection (no feature) is unsupported",
            ));
        };
        // Enum-namespace receiver: `Enum -> Variant` → `Enum::Variant`
        // (issue #283; resolution order in the module docs — fields win
        // ties, so this only fires when the receiver is not a known field).
        if let Some(literal) = self.enum_variant_literal(payload) {
            return Ok(literal);
        }
        let recv = self
            .emit(&payload.receiver, false, false)
            .map_err(|e| optional_receiver_error(call, e))?;
        Ok(format!(
            "{}.{}",
            recv,
            escape_rust_keyword(&to_snake_case(feature))
        ))
    }

    /// `SymbolReference` → field access on the receiver, resolved through
    /// the lambda frames first: the innermost frame whose parameters
    /// contain the symbol binds it (the parameter is emitted bare).
    /// Function-like refs (`explicit == true` or non-empty `args`) are
    /// unsupported; bare access to a known-optional field is refused unless
    /// sanctioned by exists/absent/default/only-exists.
    fn emit_symbol_reference(
        &mut self,
        reference: &SymbolReference,
        allow_optional_root: bool,
    ) -> Result<String, TranspileError> {
        let symbol = reference.symbol.as_str();
        if reference.explicit || !reference.args.is_empty() {
            return Err(TranspileError::new(
                "SymbolReference",
                format!("function-like reference '{symbol}(...)' is not a field access"),
            ));
        }
        // Lambda frames bind innermost-first.
        let field = escape_rust_keyword(&to_snake_case(symbol));
        for frame in self.frames.iter().rev() {
            if frame.params.iter().any(|p| p == &field) {
                return Ok(field);
            }
        }
        // Enum-namespace reference outside a qualified `Enum -> Variant`
        // literal: a type name is not a value (issue #283; resolution
        // order in the module docs).
        if self.is_enum_namespace(symbol) {
            return Err(TranspileError::new(
                "SymbolReference",
                format!("enum type name '{symbol}' outside a qualified 'Enum -> Variant' literal"),
            ));
        }
        if !allow_optional_root && self.ctx.optional_fields.contains(&field) {
            return Err(optional_field_error(&field));
        }
        Ok(format!("{}.{}", self.ctx.receiver, field))
    }

    /// The fragment the implicit variable `item` binds to: the innermost
    /// frame's implicit binding, else the receiver (top level). Under
    /// explicit lambda parameters the implicit variable is shadowed —
    /// refused.
    fn implicit_binding(&self) -> Result<String, TranspileError> {
        match self.frames.last() {
            None => Ok(self.ctx.receiver.to_string()),
            Some(frame) => match &frame.implicit {
                Some(binding) => Ok(binding.clone()),
                None => Err(TranspileError::new(
                    "ImplicitVariable",
                    "implicit variable 'item' is shadowed by explicit lambda parameters",
                )),
            },
        }
    }

    /// `exists`: modifier `none` → `.is_some()`; `single`/`multiple` →
    /// collection-length checks gated on a collection root.
    fn emit_exists(&mut self, exists: &Exists) -> Result<String, TranspileError> {
        let argument = &exists.argument;
        match exists.modifier.as_str() {
            "none" => {
                if let Some(frag) = self.emit_chain_exists(argument, false)? {
                    return Ok(frag);
                }
                Ok(format!("{}.is_some()", self.emit(argument, true, true)?))
            }
            modifier @ ("single" | "multiple") => {
                if !self.is_collection(argument) {
                    return Err(TranspileError::new(
                        "Exists",
                        format!("exists modifier '{modifier}' requires a collection field"),
                    ));
                }
                let arg = self.emit(argument, true, true)?;
                Ok(if modifier == "single" {
                    format!("{arg}.len() == 1")
                } else {
                    format!("{arg}.len() >= 2")
                })
            }
            other => Err(TranspileError::new(
                "Exists",
                format!("unknown exists modifier '{other}'"),
            )),
        }
    }

    /// `Sum` / `Min` / `Max` (bare form): gated on a numeric root; the
    /// integer subset picks the element type. Lambda-carrying Min/Max is
    /// refused (documented gap).
    fn emit_aggregate(
        &mut self,
        argument: &RuneExpr,
        has_function: bool,
        op: &str,
    ) -> Result<String, TranspileError> {
        let capitalized = kind_for(op);
        if has_function {
            return Err(TranspileError::new(
                capitalized,
                format!(
                    "{op} with an inline function is a documented gap (ambiguous min-by semantics)"
                ),
            ));
        }
        let Some(elem) = self.numeric_elem_type(argument) else {
            return Err(TranspileError::new(
                capitalized,
                format!("{op} requires numeric element type"),
            ));
        };
        let arg = self.emit(argument, false, false)?;
        Ok(match op {
            "sum" => format!("{arg}.iter().sum::<{elem}>()"),
            "min" => {
                if elem == "i64" {
                    format!("{arg}.iter().copied().fold(i64::MAX, i64::min)")
                } else {
                    format!("{arg}.iter().copied().fold(f64::INFINITY, f64::min)")
                }
            }
            _ => {
                if elem == "i64" {
                    format!("{arg}.iter().copied().fold(i64::MIN, i64::max)")
                } else {
                    format!("{arg}.iter().copied().fold(f64::NEG_INFINITY, f64::max)")
                }
            }
        })
    }

    /// `join`: collection-gated; the separator is the transpiled right
    /// operand when explicit, else the literal `", "` (module docs).
    fn emit_join(&mut self, join: &Join) -> Result<String, TranspileError> {
        if !self.is_collection(&join.left) {
            return Err(TranspileError::new(
                "Join",
                "join requires a collection field",
            ));
        }
        let l = self.emit(&join.left, false, false)?;
        let sep = if join.explicit_separator {
            self.emit(&join.right, false, false)?
        } else {
            "\", \"".to_string()
        };
        Ok(format!("{l}.join({sep})"))
    }

    /// `switch` → if-else-chain expression. Requires exactly one default
    /// case (a case without a guard); reference guards are refused
    /// (module docs). In bool position the default arm follows the issue
    /// #283 List rule (module docs) — a `List` default lowers to `false`;
    /// case expressions thread the switch's own position.
    fn emit_switch(
        &mut self,
        switch: &Switch,
        bool_position: bool,
    ) -> Result<String, TranspileError> {
        let defaults: Vec<&RuneExpr> = switch
            .cases
            .iter()
            .filter(|c| c.guard.is_none())
            .map(|c| &c.expression)
            .collect();
        if defaults.len() != 1 {
            return Err(TranspileError::new(
                "Switch",
                "switch requires exactly one default case",
            ));
        }
        let arg = self.emit(&switch.argument, false, false)?;
        let arg = wrap_operand(&switch.argument, arg);
        let default_expr = self.emit_switch_arm(defaults[0], bool_position)?;
        let mut out = String::new();
        for case in &switch.cases {
            let Some(guard) = &case.guard else {
                continue;
            };
            let expr = self.emit_switch_arm(&case.expression, bool_position)?;
            let cond = match guard {
                // The guard-derived comparison is bool-typed by
                // construction; its operands stay value-position.
                SwitchGuard::Literal(value) => {
                    format!("{arg} == {}", self.emit(value, false, false)?)
                }
                SwitchGuard::Reference(target) => {
                    return Err(TranspileError::new(
                        "Switch",
                        format!(
                            "reference guard '{target}' needs enum/choice type knowledge (documented gap)"
                        ),
                    ));
                }
            };
            if out.is_empty() {
                out = format!("if {cond} {{ {expr} }}");
            } else {
                out = format!("{out} else if {cond} {{ {expr} }}");
            }
        }
        if out.is_empty() {
            // Default-only switch: no guarded cases — emit the default
            // expression directly (`else { .. }` alone is not valid Rust).
            return Ok(default_expr);
        }
        out = format!("{out} else {{ {default_expr} }}");
        Ok(out)
    }

    /// One switch arm (case expression or default), emitted in the
    /// switch's own position — with the issue #283 List rule applied to
    /// the default-shaped situation in bool position: a `List` arm in
    /// bool position is non-bool, so it lowers to `false`. (The rule is
    /// load-bearing for the default; case expressions only thread the
    /// position.)
    fn emit_switch_arm(
        &mut self,
        expr: &RuneExpr,
        bool_position: bool,
    ) -> Result<String, TranspileError> {
        if bool_position && matches!(expr, RuneExpr::List(_)) {
            return Ok("false".to_string());
        }
        self.emit(expr, false, bool_position)
    }

    /// `if c then a else b` → if-else expression.
    ///
    /// The condition arm is always emitted in bool position. The issue
    /// #283 rule applies to the else-arm in bool position: a `List` else
    /// (the generated `full == false` empty list — and any authored list,
    /// which is indistinguishable in the payload) lowers to `false`;
    /// every other else kind is emitted normally. The then/else arms
    /// thread the conditional's own position (both branches of a
    /// bool-position conditional must be bool-shaped). In value position
    /// the `full == false` else is emitted faithfully as `vec![]`
    /// (slice 2; module docs).
    fn emit_conditional(
        &mut self,
        conditional: &Conditional,
        bool_position: bool,
    ) -> Result<String, TranspileError> {
        let cond = &conditional.r#if;
        let els = &conditional.r#else;
        let else_frag = if bool_position && matches!(**els, RuneExpr::List(_)) {
            // Issue #283: a List else in bool position is not bool.
            "false".to_string()
        } else {
            self.emit(els, false, bool_position)?
        };
        Ok(format!(
            "if {} {{ {} }} else {{ {} }}",
            wrap_operand(cond, self.emit(cond, false, true)?),
            self.emit(&conditional.then, false, bool_position)?,
            else_frag
        ))
    }

    /// Cast family: append the cast suffix to the argument fragment.
    fn emit_cast(&mut self, argument: &RuneExpr, suffix: &str) -> Result<String, TranspileError> {
        Ok(format!("{}{}", self.emit(argument, false, false)?, suffix))
    }

    /// `filter` / `extract`: emit the argument, bind the lambda frame, emit
    /// the body, and terminate the chain with `collect::<Vec<_>>()` so the
    /// fragment stays a composable collection (module docs).
    fn emit_functional(
        &mut self,
        functional: &Functional,
        op: &str,
    ) -> Result<String, TranspileError> {
        let kind = kind_for(op);
        let Some(function) = &functional.function else {
            return Err(TranspileError::new(
                kind,
                format!("function-less '{op}' payloads carry no body (documented)"),
            ));
        };
        if function.parameters.len() > 1 {
            return Err(TranspileError::new(
                kind,
                format!("multi-parameter '{op}' functions are unsupported (map-like bindings)"),
            ));
        }
        let param = match function.parameters.first() {
            None => "item".to_string(),
            Some(p) => escape_rust_keyword(&to_snake_case(p)),
        };
        let arg = self.emit(&functional.argument, false, false)?;
        self.frames.push(Frame {
            params: vec![param.clone()],
            // Implicit-parameter form: `item` IS the element binding.
            // Explicit parameters shadow the implicit variable.
            implicit: if function.parameters.is_empty() {
                Some("item".to_string())
            } else {
                None
            },
        });
        let body_frag = self.emit(&function.body, false, false);
        self.frames.pop();
        let body_frag = body_frag?;
        Ok(format!(
            "{arg}.iter().{op}(|{param}| {body_frag}).collect::<Vec<_>>()"
        ))
    }

    /// `a then b`: passthrough for a function-less `then`; call form for a
    /// named-ref function; otherwise the body is an implicit inline lambda
    /// whose implicit variable binds the argument fragment (module docs).
    fn emit_then(&mut self, functional: &Functional) -> Result<String, TranspileError> {
        let argument = &functional.argument;
        let Some(function) = &functional.function else {
            return self.emit(argument, false, false);
        };
        if !function.parameters.is_empty() {
            return Err(TranspileError::new(
                "Then",
                "parameterized then-functions are unsupported (documented)",
            ));
        }
        // Named-ref form: the body is an explicit argument-less symbol
        // reference → plain call on the transpiled argument.
        if let RuneExpr::SymbolReference(reference) = &*function.body
            && reference.explicit
            && reference.args.is_empty()
        {
            let arg = self.emit(argument, false, false)?;
            return Ok(format!("{}({arg})", reference.symbol));
        }
        let arg = self.emit(argument, false, false)?;
        let binding = if wraps_as_operand(argument) {
            format!("({arg})")
        } else {
            arg
        };
        // No matchable parameters: the only binding is the implicit
        // variable, which carries the argument FRAGMENT.
        self.frames.push(Frame {
            params: Vec::new(),
            implicit: Some(binding),
        });
        let out = self.emit(&function.body, false, false);
        self.frames.pop();
        out
    }

    /// `only exists` → conjunction of per-argument `.is_some()`, each with
    /// the exists-sanction. Exclusivity is a documented gap (module docs).
    fn emit_only_exists(&mut self, args: &[RuneExpr]) -> Result<String, TranspileError> {
        if args.is_empty() {
            return Err(TranspileError::new(
                "OnlyExists",
                "only-exists without arguments",
            ));
        }
        let mut parts = Vec::with_capacity(args.len());
        for arg in args {
            if let Some(frag) = self.emit_chain_exists(arg, false)? {
                parts.push(frag);
            } else {
                parts.push(format!("{}.is_some()", self.emit(arg, true, true)?));
            }
        }
        Ok(parts.join(" && "))
    }

    /// Binary operations: arithmetic, logical, equality, comparison, plus
    /// the word-binaries `contains` / `disjoint` / `default`.
    fn emit_binary(&mut self, binary: &Binary) -> Result<String, TranspileError> {
        if binary.card_mod.as_deref().is_some_and(|m| m != "none") {
            return Err(TranspileError::new(
                "Binary",
                "cardinality comparison (any/all =) requires collection knowledge (documented gap)",
            ));
        }
        let op = binary.op.as_str();
        let left = &*binary.left;
        let right = &*binary.right;
        // Enum-literal equality (issue #283): exactly one side an enum
        // literal, the other a bare receiver field. Anything else falls
        // through to the generic operand path (a bare OPTIONAL field on
        // either side keeps its refusal there — field-vs-field optional
        // comparison stays unsupported).
        if matches!(op, "=" | "<>")
            && let Some(frag) = self.emit_enum_equality(op, left, right)?
        {
            return Ok(frag);
        }
        let rust_op = match op {
            "+" => "+",
            "-" => "-",
            "*" => "*",
            "/" => "/",
            "and" => "&&",
            "or" => "||",
            "=" => "==",
            "<>" => "!=",
            ">" => ">",
            "<" => "<",
            ">=" => ">=",
            "<=" => "<=",
            "contains" => {
                if !self.is_collection(left) {
                    return Err(TranspileError::new(
                        "Binary",
                        "contains requires a collection receiver (string contains needs type knowledge)",
                    ));
                }
                let l = self.emit(left, false, false)?;
                let r = self.emit(right, false, false)?;
                return Ok(format!("{l}.contains(&{})", wrap_operand(right, r)));
            }
            "disjoint" => {
                if !self.is_collection(left) {
                    return Err(TranspileError::new(
                        "Binary",
                        "disjoint requires a collection receiver",
                    ));
                }
                let l = self.emit(left, false, false)?;
                let r = self.emit(right, false, false)?;
                return Ok(format!(
                    "{l}.iter().all(|x| !{}.contains(x))",
                    wrap_operand(right, r)
                ));
            }
            "default" => {
                // Sanctioned optional access: `default` IS the sanctioned
                // way to read a bare optional field.
                let l = self.emit(left, true, false)?;
                let r = self.emit(right, false, false)?;
                return Ok(format!("{l}.unwrap_or({})", wrap_operand(right, r)));
            }
            other => {
                return Err(TranspileError::new(
                    "Binary",
                    format!("unknown operator '{other}'"),
                ));
            }
        };
        // Logical operands are bool-position regardless of the ambient
        // position (a logical operation's operands are bool by
        // definition, issue #283); arithmetic and comparison operands
        // are values — the comparison itself is the bool thing.
        let operand_bool = matches!(op, "and" | "or");
        Ok(format!(
            "{} {rust_op} {}",
            self.wrap_nested_binary(left, operand_bool)?,
            self.wrap_nested_binary(right, operand_bool)?
        ))
    }

    /// Emit a binary operand, parenthesizing nested Binary/Conditional/
    /// Switch/Then subtrees so Rust precedence can never reinterpret the
    /// composition.
    fn wrap_nested_binary(
        &mut self,
        expr: &RuneExpr,
        bool_position: bool,
    ) -> Result<String, TranspileError> {
        let code = self.emit(expr, false, bool_position)?;
        Ok(wrap_operand(expr, code))
    }

    /// Whether the root of a receiver/argument chain is a known collection
    /// field.
    fn is_collection(&self, expr: &RuneExpr) -> bool {
        root_symbol(expr).is_some_and(|root| self.ctx.collection_fields.contains(&root))
    }

    /// The element type of a numeric-typed root (`i64` / `f64`), or `None`
    /// when the root is not a known numeric field.
    fn numeric_elem_type(&self, expr: &RuneExpr) -> Option<&'static str> {
        let root = root_symbol(expr)?;
        if !self.ctx.numeric_fields.contains(&root) {
            return None;
        }
        Some(if self.ctx.integer_fields.contains(&root) {
            "i64"
        } else {
            "f64"
        })
    }

    /// Whether the snake_cased name is a known receiver field in ANY field
    /// set (fields win ties over enum type names).
    fn is_known_field(&self, field: &str) -> bool {
        self.ctx.optional_fields.contains(field)
            || self.ctx.collection_fields.contains(field)
            || self.ctx.numeric_fields.contains(field)
            || self.ctx.integer_fields.contains(field)
    }

    /// Whether the raw (Pascal) symbol is an enum-namespace reference: an
    /// `enum_types` member that is NOT also a known field (tier 3 of the
    /// resolution order — fields win ties).
    fn is_enum_namespace(&self, symbol: &str) -> bool {
        self.ctx.enum_types.contains(symbol) && !self.is_known_field(&to_snake_case(symbol))
    }

    /// `FeatureCall`/`DeepFeatureCall` with an enum-namespace receiver →
    /// the qualified variant literal (`PositionStatusEnum -> Closed` →
    /// `PositionStatusEnum::Closed`, variant Pascal-cased). `None` when
    /// the receiver is not an enum-namespace reference (the generic field
    /// path applies).
    fn enum_variant_literal(&self, call: &FeatureCall) -> Option<String> {
        let RuneExpr::SymbolReference(receiver) = &*call.receiver else {
            return None;
        };
        if !self.is_enum_namespace(&receiver.symbol) {
            return None;
        }
        let feature = call.feature.as_deref()?;
        Some(format!("{}::{}", receiver.symbol, to_pascal_case(feature)))
    }

    /// The enum literal an expression denotes, when it is an
    /// `Enum -> Variant` feature call.
    fn enum_literal_of(&self, expr: &RuneExpr) -> Option<String> {
        match expr {
            RuneExpr::FeatureCall(call) | RuneExpr::DeepFeatureCall(call) => {
                self.enum_variant_literal(call)
            }
            _ => None,
        }
    }

    /// The bare receiver-field name an expression refers to, if it is a
    /// plain `SymbolReference` resolving to a field (tier 2 — not a lambda
    /// local, not an enum-namespace reference).
    fn bare_receiver_field(&self, expr: &RuneExpr) -> Option<String> {
        let RuneExpr::SymbolReference(reference) = expr else {
            return None;
        };
        let field = escape_rust_keyword(&to_snake_case(&reference.symbol));
        if self
            .frames
            .iter()
            .rev()
            .any(|f| f.params.iter().any(|p| p == &field))
        {
            return None;
        }
        if self.is_enum_namespace(&reference.symbol) {
            return None;
        }
        Some(field)
    }

    /// Enum-literal equality (issue #283): exactly one side an enum
    /// literal (`Enum -> Variant`), the other a bare receiver field.
    /// Optional field → `dto.f.as_ref() == Some(&Lit)` (`<>` → `!=`);
    /// required field → plain `dto.f == Lit`. Returns `None` when neither
    /// pairing matches — the generic operand path applies, where a bare
    /// optional field keeps its refusal (field-vs-field optional
    /// comparison stays unsupported).
    fn emit_enum_equality(
        &mut self,
        op: &str,
        left: &RuneExpr,
        right: &RuneExpr,
    ) -> Result<Option<String>, TranspileError> {
        let rust_op = if op == "=" { "==" } else { "!=" };
        for (literal_expr, field_expr) in [(left, right), (right, left)] {
            let Some(literal) = self.enum_literal_of(literal_expr) else {
                continue;
            };
            let Some(field) = self.bare_receiver_field(field_expr) else {
                continue;
            };
            if self.ctx.optional_fields.contains(&field) {
                return Ok(Some(format!(
                    "{}.{field}.as_ref() {rust_op} Some(&{literal})",
                    self.ctx.receiver
                )));
            }
            return Ok(Some(format!(
                "{}.{field} {rust_op} {literal}",
                self.ctx.receiver
            )));
        }
        Ok(None)
    }

    /// Exists/absent/only-exists argument lowering for feature CHAINS
    /// (issue #283 slice b). Returns `Ok(None)` when the argument is not
    /// a `FeatureCall`/`DeepFeatureCall` chain bottoming in a plain
    /// symbol — callers fall back to the legacy bare-fragment emission.
    ///
    /// Canonical shapes (module docs): an OPTIONAL root lowers to
    /// `dto.a.as_ref().map(|v| v.b.is_some()).unwrap_or(false)` (absent:
    /// `map(|v| v.b.is_none()).unwrap_or(true)` — a `None` root means the
    /// whole path is absent); a required root stays plain dot access; a
    /// local root (lambda frame) emits the plain path over the local.
    /// Only the root's optionality is known — deeper hops emit plain
    /// access (documented caveat class).
    fn emit_chain_exists(
        &mut self,
        argument: &RuneExpr,
        absent: bool,
    ) -> Result<Option<String>, TranspileError> {
        let Some((root, features)) = chain_parts(argument) else {
            return Ok(None);
        };
        let symbol = root.symbol.as_str();
        // A function-like root is not a field chain — legacy path refuses
        // it with the precise error.
        if root.explicit || !root.args.is_empty() {
            return Ok(None);
        }
        let field = escape_rust_keyword(&to_snake_case(symbol));
        let path = features
            .iter()
            .map(|f| escape_rust_keyword(&to_snake_case(f)))
            .collect::<Vec<_>>()
            .join(".");
        let terminal = if absent { "is_none()" } else { "is_some()" };
        // Bare-symbol argument (empty feature path): the slice-1 direct
        // shape — `recv.field.is_some()` — not the chain/map shape (which
        // would emit a stray empty segment, `v..is_some()`).
        if path.is_empty() {
            for frame in self.frames.iter().rev() {
                if frame.params.iter().any(|p| p == &field) {
                    return Ok(Some(format!("{field}.{terminal}")));
                }
            }
            if self.is_enum_namespace(symbol) {
                return Err(TranspileError::new(
                    "Exists",
                    format!("enum type name '{symbol}' cannot be exists-checked"),
                ));
            }
            return Ok(Some(format!("{}.{field}.{terminal}", self.ctx.receiver)));
        }
        // Lambda locals first (resolution order tier 1): a local-rooted
        // chain is a plain value path.
        for frame in self.frames.iter().rev() {
            if frame.params.iter().any(|p| p == &field) {
                return Ok(Some(format!("{field}.{path}.{terminal}")));
            }
        }
        if self.is_enum_namespace(symbol) {
            return Err(TranspileError::new(
                "Exists",
                format!("enum type name '{symbol}' cannot be exists-checked"),
            ));
        }
        if self.ctx.optional_fields.contains(&field) {
            let fallback = if absent { "true" } else { "false" };
            Ok(Some(format!(
                "{}.{field}.as_ref().map(|v| v.{path}.{terminal}).unwrap_or({fallback})",
                self.ctx.receiver
            )))
        } else {
            Ok(Some(format!(
                "{}.{field}.{path}.{terminal}",
                self.ctx.receiver
            )))
        }
    }
}
