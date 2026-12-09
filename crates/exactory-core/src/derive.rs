use std::collections::BTreeMap;
use std::f64::consts::{E, PI, TAU};
use std::path::Path;

use chrono::Utc;
use serde::Serialize;
use serde_json::{Value, json};

use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{read_regular_file, write_atomic_bytes};
use crate::validation::parse_strict_json;

pub const MAX_STEPS_FILE_DEPTH: usize = 32;
pub const DEFAULT_SAMPLE_COUNT: usize = 64;
pub const DEFAULT_RELATIVE_TOLERANCE: f64 = 1e-6;
const ABSOLUTE_TOLERANCE: f64 = 1e-9;
const MAX_EXPR_RECURSION_DEPTH: usize = 64;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DerivationStepResult {
    pub label: String,
    pub status: String,
    pub witness: Option<Value>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, Default)]
pub struct DerivationCounts {
    pub verified: usize,
    pub consistent: usize,
    pub invalid: usize,
    pub unparseable: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct DerivationReport {
    pub version: u32,
    pub checked_at: String,
    pub steps: Vec<DerivationStepResult>,
    pub counts: DerivationCounts,
    pub invalid: usize,
}

#[derive(Debug, Clone, Copy)]
enum NumVal {
    Real(f64),
    Complex { real: f64, imag: f64 },
}

impl NumVal {
    fn is_finite(self) -> bool {
        match self {
            Self::Real(x) => x.is_finite(),
            Self::Complex { real, imag } => real.is_finite() && imag.is_finite(),
        }
    }

    fn compute_magnitude(self) -> f64 {
        match self {
            Self::Real(x) => x.abs(),
            Self::Complex { real, imag } => real.abs().max(imag.abs()),
        }
    }

    fn as_complex(self) -> (f64, f64) {
        match self {
            Self::Real(x) => (x, 0.0),
            Self::Complex { real, imag } => (real, imag),
        }
    }

    fn require_real(self, op_name: &str) -> Result<f64, String> {
        match self {
            Self::Real(x) => Ok(x),
            Self::Complex { .. } => Err(format!("{op_name} requires a real operand")),
        }
    }

    fn to_json_value(self) -> Value {
        match self {
            Self::Real(x) => json!(x),
            Self::Complex { real, imag } => json!({ "real": real, "imag": imag }),
        }
    }

    fn add(self, other: Self) -> Self {
        match (self, other) {
            (Self::Real(a), Self::Real(b)) => Self::Real(a + b),
            _ => {
                let (ar, ai) = self.as_complex();
                let (br, bi) = other.as_complex();
                Self::Complex {
                    real: ar + br,
                    imag: ai + bi,
                }
            }
        }
    }

    fn sub(self, other: Self) -> Self {
        match (self, other) {
            (Self::Real(a), Self::Real(b)) => Self::Real(a - b),
            _ => {
                let (ar, ai) = self.as_complex();
                let (br, bi) = other.as_complex();
                Self::Complex {
                    real: ar - br,
                    imag: ai - bi,
                }
            }
        }
    }

    fn mul(self, other: Self) -> Self {
        match (self, other) {
            (Self::Real(a), Self::Real(b)) => Self::Real(a * b),
            _ => {
                let (ar, ai) = self.as_complex();
                let (br, bi) = other.as_complex();
                Self::Complex {
                    real: ar * br - ai * bi,
                    imag: ar * bi + ai * br,
                }
            }
        }
    }

    fn div(self, other: Self) -> Result<Self, String> {
        match (self, other) {
            (Self::Real(a), Self::Real(b)) => {
                if b == 0.0 {
                    return Err("division by zero".into());
                }
                Ok(Self::Real(a / b))
            }
            _ => {
                let (ar, ai) = self.as_complex();
                let (br, bi) = other.as_complex();
                let denom = br * br + bi * bi;
                if denom == 0.0 {
                    return Err("division by zero".into());
                }
                Ok(Self::Complex {
                    real: (ar * br + ai * bi) / denom,
                    imag: (ai * br - ar * bi) / denom,
                })
            }
        }
    }

    fn neg(self) -> Self {
        match self {
            Self::Real(x) => Self::Real(-x),
            Self::Complex { real, imag } => Self::Complex {
                real: -real,
                imag: -imag,
            },
        }
    }

    fn pow(self, other: Self) -> Result<Self, String> {
        match (self, other) {
            (Self::Real(a), Self::Real(b)) => {
                if a == 0.0 && b < 0.0 {
                    return Err("0.0 cannot be raised to a negative power".into());
                }
                Ok(Self::Real(a.powf(b)))
            }
            _ => {
                let (ar, ai) = self.as_complex();
                let (br, bi) = other.as_complex();
                let r = ar.hypot(ai);
                if r == 0.0 {
                    if br == 0.0 && bi == 0.0 {
                        return Ok(Self::Complex {
                            real: 1.0,
                            imag: 0.0,
                        });
                    }
                    if br > 0.0 && bi == 0.0 {
                        return Ok(Self::Complex {
                            real: 0.0,
                            imag: 0.0,
                        });
                    }
                    return Err("0.0 cannot be raised to a negative or complex power".into());
                }
                let theta = ai.atan2(ar);
                let ln_r = r.ln();
                let exp_re = br * ln_r - bi * theta;
                let exp_im = br * theta + bi * ln_r;
                let mag = exp_re.exp();
                Ok(Self::Complex {
                    real: mag * exp_im.cos(),
                    imag: mag * exp_im.sin(),
                })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    DoubleStar,
    Slash,
    DoubleSlash,
    Percent,
    LParen,
    RParen,
    Comma,
}

fn tokenize_expression(input: &str) -> Result<Vec<Token>, String> {
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'+' => {
                tokens.push(Token::Plus);
                i += 1;
            }
            b'-' => {
                tokens.push(Token::Minus);
                i += 1;
            }
            b'*' => {
                if bytes.get(i + 1) == Some(&b'*') {
                    tokens.push(Token::DoubleStar);
                    i += 2;
                } else {
                    tokens.push(Token::Star);
                    i += 1;
                }
            }
            b'/' => {
                if bytes.get(i + 1) == Some(&b'/') {
                    tokens.push(Token::DoubleSlash);
                    i += 2;
                } else {
                    tokens.push(Token::Slash);
                    i += 1;
                }
            }
            b'%' => {
                tokens.push(Token::Percent);
                i += 1;
            }
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            b'0'..=b'9' | b'.' => {
                let start = i;
                let mut has_dot = b == b'.';
                i += 1;
                while i < bytes.len() {
                    let c = bytes[i];
                    if c.is_ascii_digit() {
                        i += 1;
                    } else if c == b'.' && !has_dot {
                        has_dot = true;
                        i += 1;
                    } else if matches!(c, b'e' | b'E') {
                        i += 1;
                        if matches!(bytes.get(i), Some(b'+' | b'-')) {
                            i += 1;
                        }
                        while i < bytes.len() && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                        break;
                    } else {
                        break;
                    }
                }
                let slice = &input[start..i];
                let num: f64 = slice
                    .parse()
                    .map_err(|_| format!("invalid numeric literal '{slice}'"))?;
                tokens.push(Token::Number(num));
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let start = i;
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                tokens.push(Token::Ident(input[start..i].to_string()));
            }
            _ => {
                return Err(format!(
                    "unsupported character '{}' in expression",
                    b as char
                ));
            }
        }
    }
    Ok(tokens)
}

#[derive(Debug, Clone)]
enum Expr {
    Num(f64),
    Var(String),
    UnaryPos(Box<Expr>),
    UnaryNeg(Box<Expr>),
    BinOp {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Call {
        name: String,
        args: Vec<Expr>,
    },
}

#[derive(Debug, Clone, Copy)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    FloorDiv,
    Mod,
    Pow,
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn parse_expression(input: &str) -> Result<Expr, String> {
        let tokens = tokenize_expression(input)?;
        if tokens.is_empty() {
            return Err("empty expression".into());
        }
        let mut parser = Self {
            tokens,
            pos: 0,
            depth: 0,
        };
        let expr = parser.parse_additive()?;
        if parser.pos != parser.tokens.len() {
            return Err("unexpected trailing tokens in expression".into());
        }
        Ok(expr)
    }

    fn enter_depth(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_EXPR_RECURSION_DEPTH {
            return Err("expression nesting depth exceeded".into());
        }
        Ok(())
    }

    fn exit_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn parse_additive(&mut self) -> Result<Expr, String> {
        self.enter_depth()?;
        let mut left = self.parse_multiplicative()?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                Token::Plus => BinOp::Add,
                Token::Minus => BinOp::Sub,
                _ => break,
            };
            self.pos += 1;
            let right = self.parse_multiplicative()?;
            left = Expr::BinOp {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        self.exit_depth();
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, String> {
        self.enter_depth()?;
        let mut left = self.parse_unary()?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                Token::Star => BinOp::Mul,
                Token::Slash => BinOp::Div,
                Token::DoubleSlash => BinOp::FloorDiv,
                Token::Percent => BinOp::Mod,
                _ => break,
            };
            self.pos += 1;
            let right = self.parse_unary()?;
            left = Expr::BinOp {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        self.exit_depth();
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        self.enter_depth()?;
        let result = match self.peek() {
            Some(Token::Plus) => {
                self.pos += 1;
                Ok(Expr::UnaryPos(Box::new(self.parse_unary()?)))
            }
            Some(Token::Minus) => {
                self.pos += 1;
                Ok(Expr::UnaryNeg(Box::new(self.parse_unary()?)))
            }
            _ => self.parse_power(),
        };
        self.exit_depth();
        result
    }

    fn parse_power(&mut self) -> Result<Expr, String> {
        self.enter_depth()?;
        let base = self.parse_primary()?;
        let result = if self.peek() == Some(&Token::DoubleStar) {
            self.pos += 1;
            let exp = self.parse_unary()?;
            Ok(Expr::BinOp {
                op: BinOp::Pow,
                left: Box::new(base),
                right: Box::new(exp),
            })
        } else {
            Ok(base)
        };
        self.exit_depth();
        result
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        let tok = self.peek().cloned().ok_or("unexpected end of expression")?;
        match tok {
            Token::Number(n) => {
                self.pos += 1;
                Ok(Expr::Num(n))
            }
            Token::Ident(name) => {
                self.pos += 1;
                if matches!(name.as_str(), "True" | "False" | "None") {
                    return Err("only numeric constants are allowed".into());
                }
                if self.peek() == Some(&Token::LParen) {
                    self.pos += 1;
                    let mut args = Vec::new();
                    if self.peek() != Some(&Token::RParen) {
                        loop {
                            args.push(self.parse_additive()?);
                            match self.peek() {
                                Some(Token::Comma) => {
                                    self.pos += 1;
                                    if self.peek() == Some(&Token::RParen) {
                                        break;
                                    }
                                }
                                Some(Token::RParen) => break,
                                _ => return Err("expected ',' or ')' in function call".into()),
                            }
                        }
                    }
                    self.pos += 1;
                    Ok(Expr::Call { name, args })
                } else {
                    Ok(Expr::Var(name))
                }
            }
            Token::LParen => {
                self.pos += 1;
                let inner = self.parse_additive()?;
                if self.peek() != Some(&Token::RParen) {
                    return Err("missing closing ')'".into());
                }
                self.pos += 1;
                Ok(inner)
            }
            _ => Err(format!("unexpected token {tok:?}")),
        }
    }
}

fn evaluate_ast(expr: &Expr, vars: &BTreeMap<String, f64>) -> Result<NumVal, String> {
    match expr {
        Expr::Num(n) => Ok(NumVal::Real(*n)),
        Expr::Var(name) => {
            if let Some(&v) = vars.get(name) {
                return Ok(NumVal::Real(v));
            }
            match name.as_str() {
                "pi" => Ok(NumVal::Real(PI)),
                "e" => Ok(NumVal::Real(E)),
                "tau" => Ok(NumVal::Real(TAU)),
                _ => Err(format!("unknown name: {name}")),
            }
        }
        Expr::UnaryPos(inner) => evaluate_ast(inner, vars),
        Expr::UnaryNeg(inner) => Ok(evaluate_ast(inner, vars)?.neg()),
        Expr::BinOp { op, left, right } => {
            let l = evaluate_ast(left, vars)?;
            let r = evaluate_ast(right, vars)?;
            match op {
                BinOp::Add => Ok(l.add(r)),
                BinOp::Sub => Ok(l.sub(r)),
                BinOp::Mul => Ok(l.mul(r)),
                BinOp::Div => l.div(r),
                BinOp::FloorDiv => {
                    let a = l.require_real("//")?;
                    let b = r.require_real("//")?;
                    if b == 0.0 {
                        return Err("division by zero".into());
                    }
                    Ok(NumVal::Real((a / b).floor()))
                }
                BinOp::Mod => {
                    let a = l.require_real("%")?;
                    let b = r.require_real("%")?;
                    if b == 0.0 {
                        return Err("modulo by zero".into());
                    }
                    Ok(NumVal::Real(((a % b) + b) % b))
                }
                BinOp::Pow => l.pow(r),
            }
        }
        Expr::Call { name, args } => {
            let mut vals = Vec::with_capacity(args.len());
            for arg in args {
                vals.push(evaluate_ast(arg, vars)?);
            }
            evaluate_builtin_call(name, &vals)
        }
    }
}

fn evaluate_builtin_call(name: &str, args: &[NumVal]) -> Result<NumVal, String> {
    let require_arity = |expected: usize| -> Result<(), String> {
        if args.len() != expected {
            return Err(format!(
                "{name} expects {expected} argument(s), got {}",
                args.len()
            ));
        }
        Ok(())
    };
    let unary_real = |f: fn(f64) -> f64| -> Result<NumVal, String> {
        require_arity(1)?;
        let x = args[0].require_real(name)?;
        let res = f(x);
        if res.is_nan() {
            return Err(format!("math domain error in {name}"));
        }
        Ok(NumVal::Real(res))
    };

    match name {
        "sqrt" => unary_real(f64::sqrt),
        "exp" => unary_real(f64::exp),
        "log" => match args.len() {
            1 => {
                let x = args[0].require_real(name)?;
                if x <= 0.0 {
                    return Err("math domain error in log".into());
                }
                Ok(NumVal::Real(x.ln()))
            }
            2 => {
                let x = args[0].require_real(name)?;
                let base = args[1].require_real(name)?;
                if x <= 0.0 || base <= 0.0 || base == 1.0 {
                    return Err("math domain error in log".into());
                }
                Ok(NumVal::Real(x.ln() / base.ln()))
            }
            _ => Err(format!("log expects 1 or 2 arguments, got {}", args.len())),
        },
        "log2" => unary_real(f64::log2),
        "log10" => unary_real(f64::log10),
        "sin" => unary_real(f64::sin),
        "cos" => unary_real(f64::cos),
        "tan" => unary_real(f64::tan),
        "asin" => unary_real(f64::asin),
        "acos" => unary_real(f64::acos),
        "atan" => unary_real(f64::atan),
        "sinh" => unary_real(f64::sinh),
        "cosh" => unary_real(f64::cosh),
        "tanh" => unary_real(f64::tanh),
        "fabs" => unary_real(f64::abs),
        "floor" => unary_real(f64::floor),
        "ceil" => unary_real(f64::ceil),
        "gamma" => unary_real(libm::tgamma),
        "erf" => unary_real(libm::erf),
        "atan2" => {
            require_arity(2)?;
            Ok(NumVal::Real(
                args[0]
                    .require_real(name)?
                    .atan2(args[1].require_real(name)?),
            ))
        }
        "pow" => {
            require_arity(2)?;
            let a = args[0].require_real(name)?;
            let b = args[1].require_real(name)?;
            NumVal::Real(a).pow(NumVal::Real(b))
        }
        "hypot" => {
            require_arity(2)?;
            Ok(NumVal::Real(
                args[0]
                    .require_real(name)?
                    .hypot(args[1].require_real(name)?),
            ))
        }
        "abs" => {
            require_arity(1)?;
            match args[0] {
                NumVal::Real(x) => Ok(NumVal::Real(x.abs())),
                NumVal::Complex { real, imag } => Ok(NumVal::Real(real.hypot(imag))),
            }
        }
        "csqrt" => {
            require_arity(1)?;
            let (re, im) = args[0].as_complex();
            let r = re.hypot(im);
            let out_re = ((r + re) * 0.5).max(0.0).sqrt();
            let out_im_mag = ((r - re) * 0.5).max(0.0).sqrt();
            let out_im = if im < 0.0 { -out_im_mag } else { out_im_mag };
            Ok(NumVal::Complex {
                real: out_re,
                imag: out_im,
            })
        }
        "cexp" => {
            require_arity(1)?;
            let (re, im) = args[0].as_complex();
            let mag = re.exp();
            Ok(NumVal::Complex {
                real: mag * im.cos(),
                imag: mag * im.sin(),
            })
        }
        _ => Err(format!("function not allowed: {name}")),
    }
}

pub fn evaluate_numeric_expression(
    expression: &str,
    vars: &BTreeMap<String, f64>,
) -> CoreResult<Value> {
    let ast = Parser::parse_expression(expression).map_err(CoreError::Validation)?;
    let val = evaluate_ast(&ast, vars).map_err(CoreError::Validation)?;
    Ok(val.to_json_value())
}

fn compute_label_seed(label: &str) -> u64 {
    let mut digest: u32 = 0;
    for ch in label.chars() {
        digest = digest.wrapping_mul(131).wrapping_add(ch as u32);
    }
    if digest == 0 { 1 } else { u64::from(digest) }
}

fn build_sample_points(
    label: &str,
    ranges: &[(String, f64, f64)],
    sample_count: usize,
) -> Vec<BTreeMap<String, f64>> {
    if ranges.is_empty() {
        return vec![BTreeMap::new()];
    }
    let mut state = compute_label_seed(label);
    let mut points = Vec::with_capacity(sample_count);
    for _ in 0..sample_count {
        let mut map = BTreeMap::new();
        for (name, low, high) in ranges {
            state = (1_103_515_245u64.wrapping_mul(state).wrapping_add(12_345)) & 0x7fff_ffff;
            let unit = (state as f64) / (0x7fff_ffffu64 as f64);
            map.insert(name.clone(), low + unit * (high - low));
        }
        points.push(map);
    }
    points
}

fn check_single_step(
    step: &Value,
    index: usize,
    samples: usize,
    tolerance: f64,
) -> DerivationStepResult {
    let default_label = format!("step-{}", index + 1);
    let Some(obj) = step.as_object() else {
        return DerivationStepResult {
            label: default_label,
            status: "unparseable".into(),
            witness: None,
            detail: "step entry must be a JSON object".into(),
        };
    };

    let label = obj
        .get("label")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map_or(default_label, str::to_string);

    let (Some(from_expr), Some(to_expr)) = (
        obj.get("from").and_then(Value::as_str),
        obj.get("to").and_then(Value::as_str),
    ) else {
        return DerivationStepResult {
            label,
            status: "unparseable".into(),
            witness: None,
            detail: "step requires string 'from' and 'to' fields".into(),
        };
    };

    let mut ranges = Vec::new();
    if let Some(vars_val) = obj.get("vars")
        && !vars_val.is_null()
    {
        let Some(vars_obj) = vars_val.as_object() else {
            return DerivationStepResult {
                label,
                status: "unparseable".into(),
                witness: None,
                detail: "'vars' must be a JSON object mapping names to [low, high]".into(),
            };
        };
        for (var_name, pair) in vars_obj {
            let Some(arr) = pair.as_array() else {
                return DerivationStepResult {
                    label,
                    status: "unparseable".into(),
                    witness: None,
                    detail: format!("variable '{var_name}' range must be a 2-element list"),
                };
            };
            if arr.len() != 2 {
                return DerivationStepResult {
                    label,
                    status: "unparseable".into(),
                    witness: None,
                    detail: format!("variable '{var_name}' range must have 2 numbers"),
                };
            }
            let (Some(low), Some(high)) = (arr[0].as_f64(), arr[1].as_f64()) else {
                return DerivationStepResult {
                    label,
                    status: "unparseable".into(),
                    witness: None,
                    detail: format!("variable '{var_name}' bounds must be finite numbers"),
                };
            };
            ranges.push((var_name.clone(), low, high));
        }
    }

    let from_ast = match Parser::parse_expression(from_expr) {
        Ok(ast) => ast,
        Err(err) => {
            return DerivationStepResult {
                label,
                status: "unparseable".into(),
                witness: None,
                detail: format!("cannot parse 'from': {err}"),
            };
        }
    };
    let to_ast = match Parser::parse_expression(to_expr) {
        Ok(ast) => ast,
        Err(err) => {
            return DerivationStepResult {
                label,
                status: "unparseable".into(),
                witness: None,
                detail: format!("cannot parse 'to': {err}"),
            };
        }
    };

    let points = build_sample_points(&label, &ranges, samples);
    let mut compared_count: usize = 0;

    for point in &points {
        let left = match evaluate_ast(&from_ast, point) {
            Ok(v) => v,
            Err(err) => {
                return DerivationStepResult {
                    label,
                    status: "unparseable".into(),
                    witness: None,
                    detail: err,
                };
            }
        };
        let right = match evaluate_ast(&to_ast, point) {
            Ok(v) => v,
            Err(err) => {
                return DerivationStepResult {
                    label,
                    status: "unparseable".into(),
                    witness: None,
                    detail: err,
                };
            }
        };
        if !left.is_finite() || !right.is_finite() {
            continue;
        }
        compared_count += 1;
        let diff = left.sub(right).compute_magnitude();
        let scale = left
            .compute_magnitude()
            .max(right.compute_magnitude())
            .max(1.0);
        if diff > tolerance * scale + ABSOLUTE_TOLERANCE {
            return DerivationStepResult {
                label,
                status: "invalid".into(),
                witness: Some(json!({
                    "vars": point,
                    "from": left.to_json_value(),
                    "to": right.to_json_value(),
                    "diff": diff,
                })),
                detail: format!("difference {diff:.3e} exceeds tolerance"),
            };
        }
    }

    if compared_count == 0 {
        return DerivationStepResult {
            label,
            status: "unparseable".into(),
            witness: None,
            detail: "no finite sample points could be compared".into(),
        };
    }

    DerivationStepResult {
        label,
        status: "consistent".into(),
        witness: None,
        detail: String::new(),
    }
}

pub fn check_derivation_steps_file(
    steps_path: &Path,
    cwd: &Path,
    samples: usize,
    tolerance: f64,
) -> CoreResult<DerivationReport> {
    let bytes = read_regular_file(steps_path)
        .map_err(|e| CoreError::Usage(format!("cannot read steps file: {e}")))?;
    let raw = String::from_utf8(bytes)
        .map_err(|e| CoreError::Usage(format!("steps file is not valid UTF-8: {e}")))?;
    let parsed = parse_strict_json(&raw, MAX_STEPS_FILE_DEPTH)
        .map_err(|e| CoreError::Usage(format!("invalid steps JSON: {e}")))?;
    let items = parsed
        .as_array()
        .ok_or_else(|| CoreError::Usage("steps file root must be a JSON array".into()))?;

    let mut results = Vec::with_capacity(items.len());
    let mut counts = DerivationCounts::default();
    for (idx, item) in items.iter().enumerate() {
        let res = check_single_step(item, idx, samples, tolerance);
        match res.status.as_str() {
            "verified" => counts.verified += 1,
            "consistent" => counts.consistent += 1,
            "invalid" => counts.invalid += 1,
            _ => counts.unparseable += 1,
        }
        results.push(res);
    }

    let report = DerivationReport {
        version: 1,
        checked_at: Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        steps: results,
        invalid: counts.invalid,
        counts,
    };

    let meta_dir = cwd.join(".exactory");
    if meta_dir.is_dir() {
        let mut rendered = serde_json::to_string_pretty(&report)
            .map_err(|e| CoreError::Json(format!("failed to serialize derivation report: {e}")))?;
        rendered.push('\n');
        write_atomic_bytes(
            &meta_dir.join("derivation-check.json"),
            rendered.as_bytes(),
            false,
        )?;
    }

    Ok(report)
}
