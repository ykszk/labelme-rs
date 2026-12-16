pub use chumsky::prelude::*;
use labelme_rs::indexmap::IndexMap;
use labelme_rs::serde_json;
use labelme_rs::LabelMeDataLine;
pub use labelme_rs::{FlagSet, LabelMeData, Point};
use std::error;
use std::fmt;
use std::{
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};
use thiserror::Error;

pub mod cli;

#[derive(Clone, Debug)]
pub enum Expr {
    Num(isize),
    Var(String),

    Neg(Box<Expr>),
    Add(Box<Expr>, Box<Expr>),
    Sub(Box<Expr>, Box<Expr>),
    Mul(Box<Expr>, Box<Expr>),
    Cmp(Box<Expr>, CmpOp, Box<Expr>),
}

#[derive(Clone, Debug)]
pub enum CmpOp {
    LE,
    LT,
    GE,
    GT,
    Eq,
    NotEq,
}

pub fn parser<'src>() -> impl Parser<'src, &'src str, Expr, extra::Err<Rich<'src, char>>> + Clone {
    // Labels that are not plain identifiers can be quoted: 'C2-C3' or "C2-C3"
    let quoted = |q: char| {
        any()
            .filter(move |c: &char| *c != q)
            .repeated()
            .at_least(1)
            .to_slice()
            .delimited_by(just(q), just(q))
    };
    let ident = text::ascii::ident()
        .or(quoted('\''))
        .or(quoted('"'))
        .map(String::from)
        .padded();

    let expr = recursive(|expr| {
        let int = text::int(10)
            .map(|s: &str| Expr::Num(s.parse().unwrap()))
            .padded();

        let atom = int
            .or(expr.delimited_by(just('('), just(')')).padded())
            .or(ident.map(Expr::Var));

        let op = |c| just(c).padded();

        let unary = op('-')
            .repeated()
            .foldr(atom, |_op, rhs| Expr::Neg(Box::new(rhs)));

        let product = unary.clone().foldl(
            op('*')
                .to(Expr::Mul as fn(_, _) -> _)
                .then(unary)
                .repeated(),
            |lhs, (op, rhs)| op(Box::new(lhs), Box::new(rhs)),
        );

        let sum = product.clone().foldl(
            choice((
                op('+').to(Expr::Add as fn(_, _) -> _),
                op('-').to(Expr::Sub as fn(_, _) -> _),
            ))
            .then(product)
            .repeated(),
            |lhs, (op, rhs)| op(Box::new(lhs), Box::new(rhs)),
        );

        let cmp_op = choice((
            just("==").to(CmpOp::Eq),
            just("!=").to(CmpOp::NotEq),
            just("<=").to(CmpOp::LE),
            just("<").to(CmpOp::LT),
            just(">=").to(CmpOp::GE),
            just(">").to(CmpOp::GT),
        ));

        sum.clone()
            .foldl(cmp_op.then(sum).repeated(), |a, (op, b)| {
                Expr::Cmp(Box::new(a), op, Box::new(b))
            })
    });

    // `#` starts a comment that runs to the end of the line. A `#` inside a quoted name does not.
    let comment = just('#').then(any().repeated()).ignored();

    expr.padded()
        .then_ignore(comment.or_not())
        .then_ignore(end())
}

pub fn eval<'a>(expr: &'a Expr, vars: &Vec<(&'a String, isize)>) -> Result<isize, (isize, isize)> {
    match expr {
        Expr::Num(x) => Ok(*x),
        Expr::Neg(a) => Ok(-eval(a, vars)?),
        Expr::Add(a, b) => Ok(eval(a, vars)? + eval(b, vars)?),
        Expr::Sub(a, b) => Ok(eval(a, vars)? - eval(b, vars)?),
        Expr::Mul(a, b) => Ok(eval(a, vars)? * eval(b, vars)?),
        Expr::Cmp(a, op, b) => {
            let a = eval(a, vars)?;
            let b = eval(b, vars)?;
            let ret = match op {
                CmpOp::Eq => a == b,
                CmpOp::NotEq => a != b,
                CmpOp::LE => a <= b,
                CmpOp::LT => a < b,
                CmpOp::GE => a >= b,
                CmpOp::GT => a > b,
            };
            if ret {
                Ok(1)
            } else {
                Err((a, b))
            }
        }
        Expr::Var(name) => {
            if let Some((_, val)) = vars.iter().rev().find(|(var, _)| *var == name) {
                Ok(*val)
            } else {
                Ok(0)
            }
        }
    }
}

/// Load rules from a file, one rule per line.
/// Blank lines and lines starting with `#` are skipped.
pub fn load_rules(filename: &Path) -> std::io::Result<Vec<String>> {
    let rules: Vec<String> = BufReader::new(File::open(filename)?)
        .lines()
        .map_while(Result::ok)
        .filter(|line| {
            let line = line.trim();
            !line.is_empty() && !line.starts_with('#')
        })
        .collect();
    Ok(rules)
}

#[derive(Error, Debug)]
pub enum ParseError {
    #[error("parse error: {0}")]
    Error(String),
}

/// Parse rules
/// ```
/// let ast = lmrs::parse_rules(&vec!["a == b".into()]);
/// assert!(ast.is_ok());
/// let ast = lmrs::parse_rules(&vec!["a = b".into()]);
/// assert!(ast.is_err());
/// ```
pub fn parse_rules(rules: &[String]) -> Result<Vec<Expr>, ParseError> {
    let asts: Result<Vec<_>, _> = rules
        .iter()
        .map(|r| parser().parse(r.as_str()).into_result())
        .collect();
    asts.map_err(|parse_errs| {
        let errs: Vec<_> = parse_errs
            .into_iter()
            .map(|e| format!("Parse error: {e}"))
            .collect();
        ParseError::Error(errs.join("\n"))
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckError {
    FileNotFound,
    InvalidJson(String),
    EvaluatedFalse(String, (isize, isize)),
    EvaluatedMultipleFalses(Vec<(String, (isize, isize))>),
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckError::EvaluatedFalse(cond, (c1, c2)) => {
                write!(f, "Unsatisfied rule; \"{cond}\": {c1} vs. {c2}")
            }
            CheckError::EvaluatedMultipleFalses(errors) => {
                write!(f, "Unsatisfied rules;")?;
                let msg = errors
                    .iter()
                    .map(|(cond, (c1, c2))| format!(" \"{cond}\": {c1} vs. {c2}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                f.write_str(&msg)
            }
            _ => write!(f, "{self:?}"),
        }
    }
}

impl error::Error for CheckError {}

#[derive(PartialEq, Eq, Debug)]
pub enum CheckResult {
    Skipped,
    Passed,
}

pub fn check_json_file(
    rules: &[String],
    asts: &[Expr],
    json_filename: &Path,
    flags: &FlagSet,
    ignores: &FlagSet,
) -> Result<CheckResult, CheckError> {
    let json_data: LabelMeData = serde_json::from_reader(BufReader::new(
        File::open(json_filename).or(Err(CheckError::FileNotFound))?,
    ))
    .map_err(|err| CheckError::InvalidJson(format!("{err}")))?;
    check_json(rules, asts, json_data, flags, ignores)
}

pub fn check_jsons(
    rules: &[String],
    asts: &[Expr],
    json_line_str: &str,
    flags: &FlagSet,
    ignores: &FlagSet,
) -> Result<CheckResult, CheckError> {
    let json_data: LabelMeData = serde_json::from_str(json_line_str)
        .map_err(|err| CheckError::InvalidJson(format!("{err}")))?;
    check_json(rules, asts, json_data, flags, ignores)
}

pub fn check_json_line(
    rules: &[String],
    asts: &[Expr],
    json_line_str: &str,
    flags: &FlagSet,
    ignores: &FlagSet,
) -> Result<CheckResult, CheckError> {
    let json_data: LabelMeDataLine = serde_json::from_str(json_line_str)
        .map_err(|err| CheckError::InvalidJson(format!("{err}")))?;
    check_json(rules, asts, json_data.content, flags, ignores)
}

pub fn evaluate_rules(
    rules: &[String],
    asts: &[Expr],
    shapes: Vec<labelme_rs::Shape>,
) -> Vec<(String, (isize, isize))> {
    let mut point_map: IndexMap<String, isize> = IndexMap::new();
    for shape in shapes.into_iter() {
        let count = point_map.entry(shape.label).or_default();
        *count += 1;
    }
    let vars: Vec<_> = point_map.iter().map(|(k, v)| (k, *v)).collect();

    let errors: Vec<_> = asts
        .iter()
        .zip(rules.iter())
        .filter_map(|(ast, rule)| {
            let result = eval(ast, &vars);
            match result {
                Ok(_) => None,
                Err(vals) => Some((rule.clone(), vals)),
            }
        })
        .collect();
    errors
}

pub fn check_json(
    rules: &[String],
    asts: &[Expr],
    json_data: LabelMeData,
    flags: &FlagSet,
    ignores: &FlagSet,
) -> Result<CheckResult, CheckError> {
    let json_flags: FlagSet = json_data
        .flags
        .into_iter()
        .filter_map(|(k, v)| if v { Some(k) } else { None })
        .collect();
    if (!flags.is_empty() && json_flags.intersection(flags).count() == 0)
        || json_flags.intersection(ignores).count() > 0
    {
        return Ok(CheckResult::Skipped);
    }
    let mut errors = evaluate_rules(rules, asts, json_data.shapes);
    if errors.is_empty() {
        Ok(CheckResult::Passed)
    } else if errors.len() == 1 {
        let (rule, vals) = errors.pop().unwrap();
        Err(CheckError::EvaluatedFalse(rule, vals))
    } else {
        Err(CheckError::EvaluatedMultipleFalses(errors))
    }
}

/// Merge `right` object into `left` object
///
/// # Examples
///
/// Two JSON objects with no common key.
/// ```
/// let mut o1 = jzon::parse(r#"{"a": "b"}"#).unwrap();
/// let o2 = jzon::parse(r#"{"c": "d"}"#).unwrap();
/// lmrs::merge(&mut o1, o2);
/// assert_eq!(o1.to_string(), r#"{"a":"b","c":"d"}"#);
/// ```
///
/// Merging arrays.
/// ```
/// let mut o1 = jzon::parse(r#"{"a": [1]}"#).unwrap();
/// let o2 = jzon::parse(r#"{"a": [2]}"#).unwrap();
/// lmrs::merge(&mut o1, o2);
/// assert_eq!(o1.to_string(), r#"{"a":[1,2]}"#);
/// ```
///
/// Merging objects.
/// ```
/// let mut o1 = jzon::parse(r#"{"a": {"b":1}}"#).unwrap();
/// let o2 = jzon::parse(r#"{"a": {"c":1}}"#).unwrap();
/// lmrs::merge(&mut o1, o2);
/// assert_eq!(o1.to_string(), r#"{"a":{"b":1,"c":1}}"#);
/// ```
///
/// # Bad examples
///
/// Merging two objects with the duplicated keys
/// ```should_panic
/// let mut o1 = jzon::parse(r#"{"a": "b"}"#).unwrap();
/// let o2 = jzon::parse(r#"{"a": "d"}"#).unwrap();
/// lmrs::merge(&mut o1, o2);
/// ```
///
/// Merging two nested objects with the duplicated keys
/// ```should_panic
/// let mut o1 = jzon::parse(r#"{"a": {"b":1}}"#).unwrap();
/// let o2 = jzon::parse(r#"{"a": {"b":2}}"#).unwrap();
/// lmrs::merge(&mut o1, o2);
/// ```
pub fn merge(left: &mut jzon::JsonValue, right: jzon::JsonValue) {
    let jzon::JsonValue::Object(left) = left else {
        panic!("Invalid json input");
    };
    let jzon::JsonValue::Object(right) = right else {
        panic!("Invalid json input");
    };
    for (key, r_value) in right.into_iter() {
        if let Some(l_value) = left.get_mut(&key) {
            match l_value {
                jzon::JsonValue::Array(l) => {
                    if let jzon::JsonValue::Array(r) = r_value {
                        l.extend(r);
                    } else {
                        panic!(
                            "Invalid right-hand side type {:?} for left-hand side type (Array)",
                            r_value
                        );
                    };
                }
                jzon::JsonValue::Object(_) => {
                    if let jzon::JsonValue::Object(_) = r_value {
                        merge(l_value, r_value);
                    } else {
                        panic!("Invalid right-hand side type {:?} for left-hand side type (Object/Map)", r_value);
                    };
                }
                l => panic!(
                    "Trying to join to invalid type other than array or map: {:?} vs {:?}",
                    l, r_value
                ),
            }
        } else {
            left.insert(&key, r_value);
        }
    }
}

#[test]
fn test_quoted_ident() {
    let vars_owned: Vec<(String, isize)> = vec![
        ("C2-C3".into(), 3),
        ("TL".into(), 5),
        ("TR".into(), 2),
        ("第2 頸椎".into(), 4),
        ("it's".into(), 1),
    ];
    let vars: Vec<(&String, isize)> = vars_owned.iter().map(|(k, v)| (k, *v)).collect();
    let ev = |rule: &str| eval(&parser().parse(rule).into_result().unwrap(), &vars);
    assert_eq!(ev("'C2-C3'"), Ok(3));
    assert_eq!(ev("\"C2-C3\" == 3"), Ok(1));
    assert_eq!(ev("TL-TR"), Ok(3), "unquoted hyphen is subtraction");
    assert_eq!(ev("'TL'-'TR'"), Ok(3));
    assert_eq!(ev("'第2 頸椎' > 0"), Ok(1));
    assert_eq!(ev("\"it's\""), Ok(1));
    assert_eq!(ev("-'C2-C3' * 2"), Ok(-6));
    assert!(
        parser().parse("'' == 0").into_result().is_err(),
        "empty name"
    );
    assert!(
        parser().parse("'C2-C3 == 0").into_result().is_err(),
        "unclosed quote"
    );
    assert!(
        parser().parse("'C2-C3\" == 0").into_result().is_err(),
        "mismatched quotes"
    );
}

#[test]
fn test_comment() {
    let vars_owned: Vec<(String, isize)> = vec![("TL".into(), 1), ("C#2".into(), 2)];
    let vars: Vec<(&String, isize)> = vars_owned.iter().map(|(k, v)| (k, *v)).collect();
    let ev = |rule: &str| eval(&parser().parse(rule).into_result().unwrap(), &vars);
    assert_eq!(ev("TL > 0 # top left"), Ok(1));
    assert_eq!(ev("TL > 0#no space"), Ok(1));
    assert_eq!(ev("(TL) == 1 #"), Ok(1));
    assert_eq!(ev(" ( TL + 1 ) * 2 == 4 "), Ok(1));
    assert_eq!(ev("'C#2' == 2 # quoted # is part of the name"), Ok(1));
    assert!(parser().parse("# only a comment").into_result().is_err());

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rules.txt");
    std::fs::write(
        &path,
        "# header\nTL > 0 # inline\n\n   # indented\nTL == 1\n",
    )
    .unwrap();
    let rules = load_rules(&path).unwrap();
    assert_eq!(rules, vec!["TL > 0 # inline", "TL == 1"]);
    assert!(parse_rules(&rules).is_ok());
}

#[test]
fn test_parser_cases() {
    // Expected ASTs (Debug output), or None for rules that must be rejected
    let cases: &[(&str, Option<&str>)] = &[
        ("TL > 0", Some("Cmp(Var(\"TL\"), GT, Num(0))")),
        ("TL == TR", Some("Cmp(Var(\"TL\"), Eq, Var(\"TR\"))")),
        ("BL==BR", Some("Cmp(Var(\"BL\"), Eq, Var(\"BR\"))")),
        (
            "TL - TR == 0",
            Some("Cmp(Sub(Var(\"TL\"), Var(\"TR\")), Eq, Num(0))"),
        ),
        (
            "TL-TR==0",
            Some("Cmp(Sub(Var(\"TL\"), Var(\"TR\")), Eq, Num(0))"),
        ),
        ("-TL", Some("Neg(Var(\"TL\"))")),
        ("--TL", Some("Neg(Neg(Var(\"TL\")))")),
        ("- - TL", Some("Neg(Neg(Var(\"TL\")))")),
        (
            "-(TL + 1) * 2",
            Some("Mul(Neg(Add(Var(\"TL\"), Num(1))), Num(2))"),
        ),
        ("1 + 2 * 3", Some("Add(Num(1), Mul(Num(2), Num(3)))")),
        ("(1 + 2) * 3", Some("Mul(Add(Num(1), Num(2)), Num(3))")),
        ("2 * 3 * 4", Some("Mul(Mul(Num(2), Num(3)), Num(4))")),
        ("1 - 2 - 3", Some("Sub(Sub(Num(1), Num(2)), Num(3))")),
        (
            "1 < 2 < 3",
            Some("Cmp(Cmp(Num(1), LT, Num(2)), LT, Num(3))"),
        ),
        ("a != b", Some("Cmp(Var(\"a\"), NotEq, Var(\"b\"))")),
        ("a <= b", Some("Cmp(Var(\"a\"), LE, Var(\"b\"))")),
        ("a >= b", Some("Cmp(Var(\"a\"), GE, Var(\"b\"))")),
        ("a < b", Some("Cmp(Var(\"a\"), LT, Var(\"b\"))")),
        ("a > b", Some("Cmp(Var(\"a\"), GT, Var(\"b\"))")),
        (" ( TL ) == 1 ", Some("Cmp(Var(\"TL\"), Eq, Num(1))")),
        ("(TL)==1", Some("Cmp(Var(\"TL\"), Eq, Num(1))")),
        ("((TL))", Some("Var(\"TL\")")),
        ("'C2-C3' > 0", Some("Cmp(Var(\"C2-C3\"), GT, Num(0))")),
        ("\"C2-C3\" == 1", Some("Cmp(Var(\"C2-C3\"), Eq, Num(1))")),
        ("'第2 頸椎' > 0", Some("Cmp(Var(\"第2 頸椎\"), GT, Num(0))")),
        ("\"it's\"", Some("Var(\"it's\")")),
        ("'C#2' == 2 # c", Some("Cmp(Var(\"C#2\"), Eq, Num(2))")),
        ("TL > 0 # comment", Some("Cmp(Var(\"TL\"), GT, Num(0))")),
        ("TL > 0#c", Some("Cmp(Var(\"TL\"), GT, Num(0))")),
        ("TL #", Some("Var(\"TL\")")),
        ("_a1 == 0", Some("Cmp(Var(\"_a1\"), Eq, Num(0))")),
        ("a_b == 0", Some("Cmp(Var(\"a_b\"), Eq, Num(0))")),
        ("0", Some("Num(0)")),
        ("007", None),
        ("12345", Some("Num(12345)")),
        ("a = b", None),
        ("a ==", None),
        ("== a", None),
        ("''", None),
        ("'abc", None),
        ("'abc\"", None),
        ("a b", None),
        ("1a", None),
        ("TL >", None),
        ("(TL", None),
        ("TL)", None),
        ("# only", None),
        (
            "a == b == c",
            Some("Cmp(Cmp(Var(\"a\"), Eq, Var(\"b\")), Eq, Var(\"c\"))"),
        ),
        ("a <> b", None),
        ("a =< b", None),
        ("-", None),
        ("a * -b", Some("Mul(Var(\"a\"), Neg(Var(\"b\")))")),
        ("a--b", Some("Sub(Var(\"a\"), Neg(Var(\"b\")))")),
        ("頸椎 > 0", None),
        ("a頸 > 0", None),
        ("TL\t>\t0", Some("Cmp(Var(\"TL\"), GT, Num(0))")),
        ("\tTL > 0", Some("Cmp(Var(\"TL\"), GT, Num(0))")),
        (
            "TL > 0\t# tab comment",
            Some("Cmp(Var(\"TL\"), GT, Num(0))"),
        ),
        ("TL >", None),
        ("1 + -2", Some("Add(Num(1), Neg(Num(2)))")),
        ("9223372036854775807", Some("Num(9223372036854775807)")),
        ("- 3", Some("Neg(Num(3))")),
        ("(-3)", Some("Neg(Num(3))")),
        ("", None),
    ];
    for (rule, expected) in cases {
        let got = parser()
            .parse(rule)
            .into_result()
            .ok()
            .map(|ast| format!("{ast:?}"));
        assert_eq!(got.as_deref(), *expected, "rule: {rule:?}");
    }
}

#[test]
fn test_check_json() {
    use std::path::PathBuf;
    let rule = "TL > 0".to_string();
    let rules = vec![rule];
    let asts = parse_rules(&rules).unwrap();
    let mut filename = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    filename.push("tests/img1.json");
    assert_eq!(
        check_json_file(&rules, &asts, &filename, &FlagSet::new(), &FlagSet::new()).unwrap(),
        CheckResult::Passed,
        "Valid rule"
    );

    let rule = "X == 0".to_string();
    let rules = vec![rule];
    let asts = parse_rules(&rules).unwrap();
    let mut filename = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    filename.push("tests/img1.json");
    assert_eq!(
        check_json_file(&rules, &asts, &filename, &FlagSet::new(), &FlagSet::new()).unwrap(),
        CheckResult::Passed,
        "Non-existent variable"
    );

    let rule = "TL == 0".to_string();
    let rules = vec![rule.clone()];
    let asts = parse_rules(&rules).unwrap();
    let mut filename = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    filename.push("tests/img1.json");
    assert_eq!(
        check_json_file(&rules, &asts, &filename, &FlagSet::new(), &FlagSet::new()).unwrap_err(),
        CheckError::EvaluatedFalse(rule, (1, 0)),
        "False rule"
    );
    let (rule1, rule2) = ("TL == 0".to_string(), "TR == 1".to_string());
    let rules = vec![rule1.clone(), rule2.clone()];
    let asts = parse_rules(&rules).unwrap();
    let mut filename = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let errors = vec![(rule1, (1, 0)), (rule2, (0, 1))];
    filename.push("tests/img1.json");
    assert_eq!(
        check_json_file(&rules, &asts, &filename, &FlagSet::new(), &FlagSet::new()).unwrap_err(),
        CheckError::EvaluatedMultipleFalses(errors),
        "False rule"
    );

    let rule = "TL == TR".to_string();
    let rules = vec![rule];
    let asts = parse_rules(&rules).unwrap();
    let mut filename = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    filename.push("tests/test.json");
    assert_eq!(
        check_json_file(&rules, &asts, &filename, &FlagSet::new(), &FlagSet::new()).unwrap(),
        CheckResult::Passed,
        "Valid rule"
    );
    assert_eq!(
        check_json_file(
            &rules,
            &asts,
            &filename,
            &FlagSet::from_iter(vec!["f1".into()]),
            &FlagSet::new()
        )
        .unwrap(),
        CheckResult::Passed,
        "Test for a true flag"
    );
    assert_eq!(
        check_json_file(
            &rules,
            &asts,
            &filename,
            &FlagSet::from_iter(vec!["f2".into()]),
            &FlagSet::new()
        )
        .unwrap(),
        CheckResult::Skipped,
        "Test for a false flag"
    );
    assert_eq!(
        check_json_file(
            &rules,
            &asts,
            &filename,
            &FlagSet::new(),
            &FlagSet::from_iter(vec!["f1".into()])
        )
        .unwrap(),
        CheckResult::Skipped,
        "Test for ignoring flag"
    );
    assert_eq!(
        check_json_file(
            &rules,
            &asts,
            &filename,
            &FlagSet::from_iter(vec!["fx".into()]),
            &FlagSet::new()
        )
        .unwrap(),
        CheckResult::Skipped,
        "Test for a non-existent flag"
    );

    let rule = "TL == BL + 1".to_string();
    let rules = vec![rule.clone()];
    let asts = parse_rules(&rules).unwrap();
    let mut filename = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    filename.push("tests/test.json");
    assert_eq!(
        check_json_file(&rules, &asts, &filename, &FlagSet::new(), &FlagSet::new()).unwrap_err(),
        CheckError::EvaluatedFalse(rule, (1, 2)),
        "False rule"
    );
}
