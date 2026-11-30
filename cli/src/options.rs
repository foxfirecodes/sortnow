use std::env;
use std::ffi::{OsStr, OsString};
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;

pub struct LiveOptions {
    pub delimiter: u8,
    pub debug: bool,
    pub operands: Vec<usize>,
    pub file_list: Option<FileList>,
    pub seed_random: bool,
}

pub struct FileList {
    pub args: Range<usize>,
    pub path: OsString,
}

const LONG_VALUE: &[&[u8]] = &[
    b"batch-size",
    b"buffer-size",
    b"compress-program",
    b"field-separator",
    b"files0-from",
    b"key",
    b"output",
    b"parallel",
    b"random-source",
    b"sort",
    b"temporary-directory",
];

const LONG_FLAG: &[&[u8]] = &[
    b"check",
    b"debug",
    b"dictionary-order",
    b"general-numeric-sort",
    b"help",
    b"human-numeric-sort",
    b"ignore-case",
    b"ignore-leading-blanks",
    b"ignore-nonprinting",
    b"merge",
    b"month-sort",
    b"numeric-sort",
    b"random-sort",
    b"reverse",
    b"stable",
    b"unique",
    b"version",
    b"version-sort",
    b"zero-terminated",
];

impl LiveOptions {
    // GNU remains responsible for validating values and sorting. This scan only
    // locates input operands and identifies commands that can show a preview.
    pub fn parse(args: &[OsString]) -> Option<Self> {
        let mut options = Self {
            delimiter: b'\n',
            debug: false,
            operands: Vec::new(),
            file_list: None,
            seed_random: false,
        };
        let mut has_random_source = false;
        let posix = env::var_os("POSIXLY_CORRECT").is_some();
        let mut args = args.iter().enumerate().peekable();
        while let Some((index, argument)) = args.next() {
            let bytes = argument.as_encoded_bytes();
            if bytes == b"--" {
                options.operands.extend(args.map(|(index, _)| index));
                break;
            }
            if bytes.strip_prefix(b"+").is_some_and(|key| {
                let key = key.trim_ascii_start();
                key.strip_prefix(b"+")
                    .unwrap_or(key)
                    .first()
                    .is_some_and(u8::is_ascii_digit)
            }) {
                // Obsolete +POS1 [-POS2] syntax depends on the POSIX version.
                return None;
            }
            if let Some(bytes) = bytes.strip_prefix(b"--") {
                let equals = bytes.iter().position(|&byte| byte == b'=');
                let name = &bytes[..equals.unwrap_or(bytes.len())];
                let (name, takes_value) = long_option(name)?;
                let (value, end) = match (takes_value, equals) {
                    (true, Some(at)) => (Some(OsStr::from_bytes(&bytes[at + 1..])), index + 1),
                    (true, None) => (Some(args.next()?.1.as_os_str()), index + 2),
                    (false, None) => (None, index + 1),
                    (false, Some(_)) => return None,
                };
                match name {
                    b"check" | b"output" | b"help" | b"version" => return None,
                    b"debug" => options.debug = true,
                    b"zero-terminated" => options.delimiter = 0,
                    b"files0-from" => {
                        options.file_list = Some(FileList {
                            args: index..end,
                            path: value?.to_owned(),
                        });
                    }
                    b"random-sort" => options.seed_random = true,
                    b"random-source" => has_random_source = true,
                    b"sort" => {
                        let value = value?.as_encoded_bytes();
                        options.seed_random |= !value.is_empty() && b"random".starts_with(value);
                    }
                    b"key" => options.seed_random |= value?.as_encoded_bytes().contains(&b'R'),
                    _ => {}
                }
            } else if bytes.len() > 1 && bytes.starts_with(b"-") {
                for (offset, &flag) in bytes[1..].iter().enumerate() {
                    match flag {
                        b'c' | b'C' | b'o' => return None,
                        b'z' => options.delimiter = 0,
                        b'R' => options.seed_random = true,
                        b'k' | b'S' | b't' | b'T' => {
                            let mut value = &bytes[offset + 2..];
                            if value.is_empty() {
                                value = args.next()?.1.as_encoded_bytes();
                            }
                            options.seed_random |= flag == b'k' && value.contains(&b'R');
                            break;
                        }
                        b'y' => {
                            // GNU treats a separate non-numeric value as an operand.
                            if offset + 2 == bytes.len()
                                && args
                                    .peek()?
                                    .1
                                    .as_encoded_bytes()
                                    .iter()
                                    .all(u8::is_ascii_digit)
                            {
                                args.next();
                            }
                            break;
                        }
                        b'b' | b'd' | b'f' | b'g' | b'h' | b'i' | b'm' | b'M' | b'n' | b'r'
                        | b's' | b'u' | b'V' => {}
                        _ => return None,
                    }
                }
            } else {
                options.operands.push(index);
                if posix {
                    for (index, value) in args {
                        if value.as_encoded_bytes().starts_with(b"-o") {
                            return None;
                        }
                        options.operands.push(index);
                    }
                    break;
                }
            }
        }
        options.seed_random &= !has_random_source;
        Some(options)
    }
}

fn long_option(prefix: &[u8]) -> Option<(&'static [u8], bool)> {
    let mut matches = LONG_VALUE
        .iter()
        .map(|&name| (name, true))
        .chain(LONG_FLAG.iter().map(|&name| (name, false)))
        .filter(|(name, _)| name.starts_with(prefix));
    let first = matches.next()?;
    if first.0 == prefix {
        return Some(first);
    }
    match matches.next() {
        None => Some(first),
        Some(second) => std::iter::once(second)
            .chain(matches)
            .find(|(name, _)| *name == prefix),
    }
}
