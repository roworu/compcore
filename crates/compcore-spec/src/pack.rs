//! specs of thousands of commands, packed so that only the ones being typed are read. a packed
//! spec is a series of gzip members:
//!
//!   index   json `{ "spec": .., "parts": { "ec2": [offset, length], .. } }`
//!   parts   a subcommand's spec each, by its path, at an offset from the end of the index
//!
//! a subcommand with a part of its own is only a name and a description where it is listed,
//! and that goes for the subcommands of parts too

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    io::{Read, Write},
    sync::OnceLock,
};

use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize};

use crate::Spec;

// subcommands of less json than this stay in their parent: they are read in no time, and
// small parts compress badly
const MIN_PART: usize = 2 * 1024;

#[derive(Serialize, Deserialize)]
struct Index {
    spec: Spec,
    parts: BTreeMap<String, (usize, usize)>,
}

/// the packed form of `spec`
pub fn pack(spec: &Spec) -> Result<Vec<u8>, String> {
    let mut parts = BTreeMap::new();
    let mut data = Vec::new();
    let spec = split(spec, "", &mut parts, &mut data)?;
    let mut packed = gzip(&Index { spec, parts })?;
    packed.extend(data);
    Ok(packed)
}

/// `spec` with its big subcommands moved to parts
fn split(
    spec: &Spec,
    path: &str,
    parts: &mut BTreeMap<String, (usize, usize)>,
    data: &mut Vec<u8>,
) -> Result<Spec, String> {
    let mut spec = spec.clone();
    for sub in &mut spec.subcommands {
        if json(sub)?.len() < MIN_PART {
            continue;
        }
        let path = join(path, sub);
        let part = gzip(&split(sub, &path, parts, data)?)?;
        if parts.insert(path, (data.len(), part.len())).is_some() {
            return Err(format!("two subcommands named {}", sub.name.all()[0]));
        }
        data.extend(part);
        sub.options.clear();
        sub.subcommands.clear();
        sub.args = Default::default();
    }
    Ok(spec)
}

/// the path of `sub` in the command at `path`
pub fn join(path: &str, sub: &Spec) -> String {
    let name = &sub.name.all()[0];
    match path {
        "" => name.clone(),
        path => format!("{path} {name}"),
    }
}

fn json(value: &impl Serialize) -> Result<Vec<u8>, String> {
    serde_json_lenient::to_vec(value).map_err(|error| error.to_string())
}

fn gzip(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let mut gzip = GzEncoder::new(Vec::new(), Compression::best());
    gzip.write_all(&json(value)?)
        .and_then(|()| gzip.finish())
        .map_err(|error| error.to_string())
}

struct Part {
    offset: usize,
    len: usize,
    spec: OnceLock<Option<Spec>>,
}

/// a packed spec, whose parts are read the first time they are asked for
pub struct Packed {
    bytes: Cow<'static, [u8]>,
    /// the command itself
    pub top: Spec,
    parts: HashMap<String, Part>,
}

impl Packed {
    /// reads the index of a packed spec
    pub fn open(bytes: Cow<'static, [u8]>) -> Result<Packed, String> {
        let mut text = Vec::new();
        let mut index = GzDecoder::new(&bytes[..]);
        index
            .read_to_end(&mut text)
            .map_err(|error| format!("not gzip: {error}"))?;
        let start = bytes.len() - index.into_inner().len();
        let index: Index =
            serde_json_lenient::from_slice(&text).map_err(|error| error.to_string())?;
        let parts = index.parts.into_iter().map(|(path, (offset, len))| {
            let part = Part {
                offset: start + offset,
                len,
                spec: OnceLock::new(),
            };
            (path, part)
        });
        Ok(Packed {
            parts: parts.collect(),
            top: index.spec,
            bytes,
        })
    }

    /// the subcommand at `path`, like `ec2`, when it has a part of its own
    pub fn part(&self, path: &str) -> Option<&Spec> {
        let part = self.parts.get(path)?;
        part.spec.get_or_init(|| self.read(part)).as_ref()
    }

    fn read(&self, part: &Part) -> Option<Spec> {
        let bytes = self.bytes.get(part.offset..part.offset + part.len)?;
        let mut text = Vec::new();
        GzDecoder::new(bytes).read_to_end(&mut text).ok()?;
        serde_json_lenient::from_slice(&text).ok()
    }

    /// the spec with everything in it, as it was before it was packed. parts that weren't
    /// asked for yet are not kept
    pub fn whole(&self) -> Option<Spec> {
        self.fill(self.top.clone(), "")
    }

    fn fill(&self, mut spec: Spec, path: &str) -> Option<Spec> {
        for sub in &mut spec.subcommands {
            let path = join(path, sub);
            if let Some(part) = self.parts.get(&path) {
                *sub = self.read(part)?;
            }
            *sub = self.fill(std::mem::take(sub), &path)?;
        }
        Some(spec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn big_subcommands_are_read_when_asked_for() {
        let long = "x".repeat(MIN_PART);
        let spec = crate::parse(&format!(
            r#"{{ "name": "cloud", "options": [{{ "name": "--region" }}], "subcommands": [
                {{ "name": "small", "options": [{{ "name": "--here" }}] }},
                {{ "name": ["net", "n"], "description": "Networks", "options": [{{ "name": "--all" }}],
                  "subcommands": [
                    {{ "name": "list" }},
                    {{ "name": "create", "options": [{{ "name": "--big", "description": "{long}" }}] }}
                ] }}
            ] }}"#
        ))
        .unwrap();
        let packed = Packed::open(pack(&spec).unwrap().into()).unwrap();
        let [small, net] = packed.top.subcommands.as_slice() else {
            panic!("{:?}", packed.top);
        };
        assert_eq!(small.options.len(), 1);
        assert!(packed.part("small").is_none());
        assert_eq!(net.description.as_deref(), Some("Networks"));
        assert!(net.name.contains("n") && net.options.is_empty() && net.subcommands.is_empty());
        let net = packed.part("net").unwrap();
        assert_eq!((net.options.len(), net.subcommands.len()), (1, 2));
        assert!(net.subcommands[1].options.is_empty());
        assert_eq!(packed.part("net create").unwrap().options.len(), 1);
        assert_eq!(packed.whole().unwrap(), spec);
        assert!(Packed::open(b"{}".to_vec().into()).is_err());
    }
}
