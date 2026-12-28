//! The expressions values, states and faults are computed with: C-like, plus
//! `#` (bit test: `X#3` is bit 3 of X), text and a few `$Name$(…)` functions.
//!
//! A name with no value makes the whole result unknown (`None`) if it is
//! needed for it. It is never taken as zero.

/// A computed value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Num(f64),
    /// bytes read from the module, not interpreted yet
    Raw(Vec<u8>),
    Text(String),
}

impl Value {
    pub fn num(&self) -> Option<f64> {
        match self {
            Value::Num(n) => Some(*n),
            Value::Raw(b) => Some(b.iter().fold(0f64, |a, x| a * 256.0 + f64::from(*x))),
            Value::Text(s) => s.trim().parse().ok(),
        }
    }

    /// As shown to the user. `digits`: decimals of a number.
    pub fn show(&self, digits: Option<usize>) -> String {
        match self {
            Value::Num(n) => match digits {
                Some(d) => format!("{n:.d$}"),
                None => number(*n),
            },
            Value::Raw(b) => crate::hex_text(b),
            Value::Text(s) => s.clone(),
        }
    }
}

/// A number without needless decimals.
fn number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        return format!("{}", n as i64);
    }
    let s = format!("{n:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Text(String),
    Name(usize),
    Func(String),
    Op(&'static str),
}

const OPS: [&str; 21] = [
    "**", "||", "&&", "==", "!=", "<=", ">=", "<", ">", "?", ":", "(", ")", "+", "-", "*", "/",
    "#", "&", "|", "!",
];

#[derive(Debug, Clone, PartialEq)]
enum Node {
    Num(f64),
    Text(String),
    Name(usize),
    Call(String, Box<Node>),
    Neg(Box<Node>),
    Not(Box<Node>),
    Bin(&'static str, Box<Node>, Box<Node>),
    If(Box<Node>, Box<Node>, Box<Node>),
}

/// A parsed expression with the names it uses.
#[derive(Debug, Clone, PartialEq)]
pub struct Formula {
    root: Node,
    names: Vec<String>,
}

/// Several times what real expressions need, and far from the stack's end.
const MAX_DEPTH: usize = 120;

impl Formula {
    /// `names`: the values the expression may use. Their spelling is free, so
    /// they have to be known to split the text.
    pub fn parse(src: &str, names: &[String]) -> Result<Self, String> {
        let toks = tokens(src, names)?;
        let mut p = Parser {
            toks: &toks,
            at: 0,
            depth: 0,
        };
        let root = p.ternary()?;
        if p.at != toks.len() {
            return Err(format!("unexpected {:?} in {src:?}", toks[p.at]));
        }
        Ok(Self {
            root,
            names: names.to_vec(),
        })
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn eval(&self, get: &dyn Fn(&str) -> Option<Value>) -> Option<Value> {
        self.run(&self.root, get)
    }

    fn run(&self, n: &Node, get: &dyn Fn(&str) -> Option<Value>) -> Option<Value> {
        let truth = |b: bool| Some(Value::Num(if b { 1.0 } else { 0.0 }));
        Some(match n {
            Node::Num(v) => Value::Num(*v),
            Node::Text(s) => Value::Text(s.clone()),
            Node::Name(i) => get(&self.names[*i])?,
            Node::Neg(a) => Value::Num(-self.run(a, get)?.num()?),
            Node::Not(a) => return truth(self.run(a, get)?.num()? == 0.0),
            Node::If(c, a, b) => {
                return if self.run(c, get)?.num()? != 0.0 {
                    self.run(a, get)
                } else {
                    self.run(b, get)
                }
            }
            Node::Call(f, a) => call(f, self.run(a, get)?)?,
            Node::Bin("||", a, b) => {
                if self.run(a, get)?.num()? != 0.0 {
                    return truth(true);
                }
                return truth(self.run(b, get)?.num()? != 0.0);
            }
            Node::Bin("&&", a, b) => {
                if self.run(a, get)?.num()? == 0.0 {
                    return truth(false);
                }
                return truth(self.run(b, get)?.num()? != 0.0);
            }
            Node::Bin(op, a, b) => {
                let (a, b) = (self.run(a, get)?, self.run(b, get)?);
                if matches!(a, Value::Text(_)) || matches!(b, Value::Text(_)) {
                    match *op {
                        "+" => return Some(Value::Text(a.show(None) + &b.show(None))),
                        "==" => return truth(a.show(None) == b.show(None)),
                        "!=" => return truth(a.show(None) != b.show(None)),
                        _ => {}
                    }
                }
                let (x, y) = (a.num()?, b.num()?);
                let whole = |v: f64| (v.abs() < 9.0e18).then_some(v as i64);
                let v = match *op {
                    "==" => return truth(x == y),
                    "!=" => return truth(x != y),
                    "<" => return truth(x < y),
                    ">" => return truth(x > y),
                    "<=" => return truth(x <= y),
                    ">=" => return truth(x >= y),
                    "+" => x + y,
                    "-" => x - y,
                    "*" => x * y,
                    "/" => x / y,
                    "**" => x.powf(y),
                    "&" => (whole(x)? & whole(y)?) as f64,
                    "|" => (whole(x)? | whole(y)?) as f64,
                    "#" => {
                        let bit = u32::try_from(whole(y)?).ok()?;
                        (whole(x)?.checked_shr(bit)? & 1) as f64
                    }
                    _ => return None,
                };
                if !v.is_finite() {
                    return None;
                }
                Value::Num(v)
            }
        })
    }
}

fn call(name: &str, v: Value) -> Option<Value> {
    let bytes = match &v {
        Value::Raw(b) => b.clone(),
        Value::Text(s) => crate::hex_bytes(s)?,
        Value::Num(n) => {
            let h = format!("{:X}", *n as u64);
            crate::hex_bytes(&if h.len() % 2 == 1 { format!("0{h}") } else { h })?
        }
    };
    // empty places of a memory read as FF or 00
    let clean = |s: String| {
        s.chars()
            .filter(|c| !c.is_control() && *c != '\u{FFFD}')
            .collect::<String>()
            .trim()
            .to_string()
    };
    Some(match name {
        "HexaToAscii" => {
            let end = bytes
                .iter()
                .rposition(|b| !matches!(b, 0x00 | 0xFF))
                .map_or(0, |i| i + 1);
            Value::Text(clean(bytes[..end].iter().map(|&b| b as char).collect()))
        }
        "HexaToUTF8" => Value::Text(clean(String::from_utf8_lossy(&bytes).into_owned())),
        "HexaToString" => Value::Text(crate::hex_text(&bytes)),
        "HexaToDec" => Value::Num(Value::Raw(bytes).num()?),
        _ => return None,
    })
}

fn tokens(src: &str, names: &[String]) -> Result<Vec<Tok>, String> {
    // the longest name wins: one can be the start of another
    let mut order: Vec<usize> = (0..names.len()).filter(|&i| !names[i].is_empty()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(names[i].len()));
    let mut out = Vec::new();
    let mut rest = src;
    'next: loop {
        rest = rest.trim_start();
        let Some(c) = rest.chars().next() else {
            return Ok(out);
        };
        for &i in &order {
            if let Some(r) = rest.strip_prefix(names[i].as_str()) {
                out.push(Tok::Name(i));
                rest = r;
                continue 'next;
            }
        }
        if c == '"' {
            let end = rest[1..].find('"').ok_or("text without an end")? + 1;
            out.push(Tok::Text(rest[1..end].to_string()));
            rest = &rest[end + 1..];
            continue;
        }
        if c == '$' {
            let end = rest[1..].find('$').ok_or("function without an end")? + 1;
            out.push(Tok::Func(rest[1..end].trim().to_string()));
            rest = &rest[end + 1..];
            continue;
        }
        if let Some(h) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
            let n = h.bytes().take_while(u8::is_ascii_hexdigit).count();
            let v = u64::from_str_radix(&h[..n], 16).map_err(|e| format!("0x{}: {e}", &h[..n]))?;
            out.push(Tok::Num(v as f64));
            rest = &h[n..];
            continue;
        }
        if c.is_ascii_digit() || c == '.' {
            let n = rest
                .bytes()
                .take_while(|b| b.is_ascii_digit() || *b == b'.')
                .count();
            // 1.5E-3
            let mut end = n;
            let exp = &rest[n..];
            if exp.starts_with(['e', 'E']) {
                let sign = usize::from(exp[1..].starts_with(['+', '-']));
                let digits = exp[1 + sign..]
                    .bytes()
                    .take_while(u8::is_ascii_digit)
                    .count();
                if digits > 0 {
                    end = n + 1 + sign + digits;
                }
            }
            let v = rest[..end]
                .parse()
                .map_err(|_| format!("bad number {}", &rest[..end]))?;
            out.push(Tok::Num(v));
            rest = &rest[end..];
            continue;
        }
        for op in OPS {
            if let Some(r) = rest.strip_prefix(op) {
                out.push(Tok::Op(op));
                rest = r;
                continue 'next;
            }
        }
        return Err(format!("unexpected {c:?} in {src:?}"));
    }
}

struct Parser<'a> {
    toks: &'a [Tok],
    at: usize,
    depth: usize,
}

/// Binary operators, weakest first.
const LEVELS: [&[&str]; 10] = [
    &["||"],
    &["&&"],
    &["|"],
    &["&"],
    &["==", "!="],
    &["<=", ">=", "<", ">"],
    &["+", "-"],
    &["*", "/"],
    &["**"],
    &["#"],
];

impl Parser<'_> {
    fn op(&mut self, wanted: &[&'static str]) -> Option<&'static str> {
        match self.toks.get(self.at) {
            Some(Tok::Op(o)) if wanted.contains(o) => {
                self.at += 1;
                Some(o)
            }
            _ => None,
        }
    }

    fn ternary(&mut self) -> Result<Node, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("nested too deep".into());
        }
        let c = self.binary(0)?;
        let out = if self.op(&["?"]).is_some() {
            let a = self.ternary()?;
            self.op(&[":"]).ok_or("':' is missing")?;
            let b = self.ternary()?;
            Node::If(Box::new(c), Box::new(a), Box::new(b))
        } else {
            c
        };
        self.depth -= 1;
        Ok(out)
    }

    fn binary(&mut self, level: usize) -> Result<Node, String> {
        let Some(ops) = LEVELS.get(level) else {
            return self.unary();
        };
        let mut a = self.binary(level + 1)?;
        while let Some(op) = self.op(ops) {
            let b = self.binary(level + 1)?;
            a = Node::Bin(op, Box::new(a), Box::new(b));
        }
        Ok(a)
    }

    fn unary(&mut self) -> Result<Node, String> {
        let t = self.toks.get(self.at).ok_or("the expression ends early")?;
        self.at += 1;
        Ok(match t {
            Tok::Num(n) => Node::Num(*n),
            Tok::Text(s) => Node::Text(s.clone()),
            Tok::Name(i) => Node::Name(*i),
            Tok::Op("-") => Node::Neg(Box::new(self.unary()?)),
            Tok::Op("+") => self.unary()?,
            Tok::Op("!") => Node::Not(Box::new(self.unary()?)),
            Tok::Op("(") => {
                let n = self.ternary()?;
                self.op(&[")"]).ok_or("')' is missing")?;
                n
            }
            Tok::Func(f) => {
                self.op(&["("]).ok_or("'(' is missing")?;
                let n = self.ternary()?;
                self.op(&[")"]).ok_or("')' is missing")?;
                Node::Call(f.clone(), Box::new(n))
            }
            Tok::Op(o) => return Err(format!("unexpected {o}")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calc(src: &str) -> Option<Value> {
        let names: Vec<String> = ["_A", "_AB", "_VIN", "_GONE"].map(String::from).to_vec();
        Formula::parse(src, &names).unwrap().eval(&|n| match n {
            "_A" => Some(Value::Raw(vec![0x0A])),
            "_AB" => Some(Value::Num(-3.0)),
            "_VIN" => Some(Value::Raw(b"VF1\xFF\xFF".to_vec())),
            _ => None,
        })
    }
    fn num(src: &str) -> f64 {
        calc(src).unwrap().num().unwrap()
    }

    #[test]
    fn numbers_and_order() {
        assert_eq!(num("1+2*3"), 7.0);
        assert_eq!(num("(1.0 * (3.5*_A)) /100"), 0.35);
        assert_eq!(num("_AB - -1"), -2.0);
        assert_eq!(num("2**3"), 8.0);
        assert_eq!(num("1.5E-1"), 0.15);
        assert_eq!(num("7/2"), 3.5);
        assert_eq!(num("(_A==0x0A)?((_AB<0)?4:5):6"), 4.0);
        assert_eq!(num("0?1:0?2:3"), 3.0);
    }

    #[test]
    fn bits() {
        // 0x0A = 1010
        for (i, bit) in [0.0, 1.0, 0.0, 1.0].into_iter().enumerate() {
            assert_eq!(num(&format!("_A#{i}")), bit);
        }
        assert_eq!(num("((_A#1== 0x01)&&(_A#0== 0x00))?1:0"), 1.0);
        assert_eq!(num("_A & 0x02"), 2.0);
    }

    #[test]
    fn text() {
        assert_eq!(calc("$HexaToAscii$(_VIN)"), Some(Value::Text("VF1".into())));
        assert_eq!(calc("$HexaToString$(_A)"), Some(Value::Text("0A".into())));
        assert_eq!(calc("$HexaToDec$(_A)"), Some(Value::Num(10.0)));
        assert_eq!(
            calc("$HexaToDec$(_A)+\".\"+_A").map(|v| v.show(None)),
            Some("10.0A".into())
        );
    }

    #[test]
    fn a_missing_value_is_not_zero() {
        assert_eq!(calc("_GONE"), None);
        assert_eq!(calc("(_GONE==0)?1:0"), None);
        // but it does not matter where it is not needed
        assert_eq!(num("(_A==1)?_GONE:5"), 5.0);
        assert_eq!(num("(_A==10)||(_GONE==0)"), 1.0);
        assert_eq!(calc("1/0"), None);
    }

    #[test]
    fn broken_expressions() {
        for bad in ["", "1+", "(1", "_X", "1 2", "$F$1", "\"a", "?1:2"] {
            assert!(Formula::parse(bad, &[]).is_err(), "{bad}");
        }
        assert!(Formula::parse(&"(".repeat(5000), &[]).is_err());
    }

    #[test]
    fn shown_numbers() {
        assert_eq!(Value::Num(3.0).show(None), "3");
        assert_eq!(Value::Num(0.12345).show(None), "0.1235");
        assert_eq!(Value::Num(12.0).show(Some(1)), "12.0");
        assert_eq!(Value::Num(-0.5).show(None), "-0.5");
    }
}
