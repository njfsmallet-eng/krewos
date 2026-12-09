//! Compile-time GLSL shader obfuscator and JS comment/whitespace minifier for `SHELL_PROGRESSIVE_JS`.
//!
//! Keeps `src/js/*.js` human-readable and documented in the private repository while ensuring
//! the served bundle (`SHELL_PROGRESSIVE_JS` in both `krewos` and `krewos_web.wasm`) strips
//! all comments and obfuscates GLSL shader internals, uniforms, attributes, and varyings.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::PathBuf;

const JS_MODULE_NAMES: &[&str] = &[
    "00_prelude.js",
    "10_core.js",
    "20_api.js",
    "30_events.js",
    "40_presence.js",
    "50_sigil.js",
    "60_constellation.js",
    "62_orrery.js",
    "70_stream.js",
    "72_lightbox.js",
    "75_composer_souffle.js",
    "78_composer_attachments.js",
    "80_souffle.js",
    "85_genesis.js",
    "90_circles.js",
    "92_workspace.js",
    "93_browser.js",
    "94_routines.js",
    "95_vault.js",
    "96_terminal.js",
    "97_permissions.js",
    "98_diff.js",
    "99_boot.js",
];

const GLSL_CHUNK_NAMES: &[&str] = &[
    "GLSL_BODY_UNIFORMS",
    "GLSL_BODY_CORE_EXT",
    "GLSL_BODY_VORONOI",
    "GLSL_BODY_RIDGED_FAST",
    "GLSL_BODY_PLANET_COMMON",
];

const SHADER_CONST_NAMES: &[&str] = &[
    "SKY_VERTEX",
    "SKY_FRAGMENT",
    "DISC_VERTEX",
    "DISC_FRAGMENT",
    "ASTEROID_VERTEX",
    "ASTEROID_FRAGMENT",
    "DEBRIS_VERTEX",
    "DEBRIS_FRAGMENT",
    "RING_VERTEX",
    "RING_FRAGMENT",
    "CORONA_VERTEX",
    "CORONA_FRAGMENT",
    "HALO_VERTEX",
    "HALO_FRAGMENT",
    "PETROVA_VERTEX",
    "PETROVA_FRAGMENT",
    "BODY_VERTEX",
    "BODY_STAR_FRAGMENT",
    "BODY_RINGED_FRAGMENT",
    "BODY_GAS_FRAGMENT",
    "BODY_ROCKY_FRAGMENT",
    "BODY_MOON_FRAGMENT",
];

const GLSL_RESERVED: &[&str] = &[
    // Keywords & storage/type qualifiers
    "attribute",
    "const",
    "uniform",
    "varying",
    "break",
    "continue",
    "do",
    "for",
    "while",
    "if",
    "else",
    "in",
    "out",
    "inout",
    "float",
    "int",
    "uint",
    "void",
    "bool",
    "true",
    "false",
    "invariant",
    "discard",
    "return",
    "mat2",
    "mat3",
    "mat4",
    "vec2",
    "vec3",
    "vec4",
    "ivec2",
    "ivec3",
    "ivec4",
    "bvec2",
    "bvec3",
    "bvec4",
    "sampler2D",
    "samplerCube",
    "struct",
    "precision",
    "highp",
    "mediump",
    "lowp",
    "main",
    // Built-in variables & Three.js standard attributes/uniforms
    "gl_Position",
    "gl_PointSize",
    "gl_FragColor",
    "gl_FragCoord",
    "gl_FrontFacing",
    "gl_PointCoord",
    "gl_MaxVertexAttribs",
    "gl_MaxVertexUniformVectors",
    "gl_MaxVaryingVectors",
    "gl_MaxVertexTextureImageUnits",
    "gl_MaxCombinedTextureImageUnits",
    "gl_MaxTextureImageUnits",
    "gl_MaxFragmentUniformVectors",
    "gl_MaxDrawBuffers",
    "position",
    "normal",
    "uv",
    "uv2",
    "color",
    "tangent",
    "instanceMatrix",
    "instanceColor",
    "modelMatrix",
    "modelViewMatrix",
    "projectionMatrix",
    "viewMatrix",
    "normalMatrix",
    "cameraPosition",
    "isOrthographic",
    // Built-in GLSL functions
    "radians",
    "degrees",
    "sin",
    "cos",
    "tan",
    "asin",
    "acos",
    "atan",
    "sinh",
    "cosh",
    "tanh",
    "asinh",
    "acosh",
    "atanh",
    "pow",
    "exp",
    "log",
    "exp2",
    "log2",
    "sqrt",
    "inversesqrt",
    "abs",
    "sign",
    "floor",
    "trunc",
    "round",
    "roundEven",
    "ceil",
    "fract",
    "mod",
    "modf",
    "min",
    "max",
    "clamp",
    "mix",
    "step",
    "smoothstep",
    "isnan",
    "isinf",
    "length",
    "distance",
    "dot",
    "cross",
    "normalize",
    "faceforward",
    "reflect",
    "refract",
    "matrixCompMult",
    "outerProduct",
    "transpose",
    "determinant",
    "inverse",
    "lessThan",
    "lessThanEqual",
    "greaterThan",
    "greaterThanEqual",
    "equal",
    "notEqual",
    "any",
    "all",
    "not",
    "texture2D",
    "texture2DProj",
    "texture2DLod",
    "texture2DProjLod",
    "textureCube",
    "textureCubeLod",
    "texture",
    "dFdx",
    "dFdy",
    "fwidth",
];

fn main() {
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set"));
    let js_dir = manifest_dir.join("src").join("js");

    let mut bundle = String::with_capacity(256 * 1024);
    for name in JS_MODULE_NAMES {
        let path = js_dir.join(name);
        println!("cargo::rerun-if-changed={}", path.display());
        let raw = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let processed = if *name == "62_orrery.js" {
            obfuscate_orrery_module(&raw)
        } else {
            raw
        };
        let stripped = strip_js_comments_and_blank_lines(&processed);
        bundle.push_str(&stripped);
        bundle.push('\n');
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR must be set"));
    let out_file = out_dir.join("shell_progressive_bundle.js");
    fs::write(&out_file, bundle)
        .unwrap_or_else(|e| panic!("failed to write {}: {e}", out_file.display()));
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GlslToken {
    Ident(String),
    Number(String),
    Punct(String),
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn strip_c_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

fn tokenize_glsl(src: &str) -> Vec<GlslToken> {
    let clean = strip_c_comments(src);
    let bytes = clean.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            tokens.push(GlslToken::Ident(clean[start..i].to_string()));
            continue;
        }
        if b.is_ascii_digit() || (b == b'.' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
        {
            let start = i;
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                if c.is_ascii_alphanumeric()
                    || c == b'.'
                    || ((c == b'+' || c == b'-') && (bytes[i - 1] == b'e' || bytes[i - 1] == b'E'))
                {
                    i += 1;
                } else {
                    break;
                }
            }
            tokens.push(GlslToken::Number(clean[start..i].to_string()));
            continue;
        }
        // Multi-char operators
        if i + 1 < bytes.len() {
            let two = &clean[i..i + 2];
            if matches!(
                two,
                "==" | "!="
                    | "<="
                    | ">="
                    | "&&"
                    | "||"
                    | "++"
                    | "--"
                    | "+="
                    | "-="
                    | "*="
                    | "/="
                    | "<<"
                    | ">>"
            ) {
                tokens.push(GlslToken::Punct(two.to_string()));
                i += 2;
                continue;
            }
        }
        tokens.push(GlslToken::Punct(clean[i..i + 1].to_string()));
        i += 1;
    }
    tokens
}

fn short_ident(mut index: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut chars = Vec::new();
    loop {
        chars.push(ALPHABET[index % ALPHABET.len()] as char);
        index /= ALPHABET.len();
        if index == 0 {
            break;
        }
        index -= 1;
    }
    chars.reverse();
    let mut s = String::with_capacity(chars.len() + 1);
    s.push('_');
    for c in chars {
        s.push(c);
    }
    s
}

fn minify_and_obfuscate_glsl(
    src: &str,
    shared_renames: &BTreeMap<String, String>,
    reserved: &BTreeSet<&'static str>,
) -> String {
    let tokens = tokenize_glsl(src);
    let mut local_renames: BTreeMap<String, String> = BTreeMap::new();
    let mut next_local_idx = 0usize;

    let mut mapped_tokens: Vec<GlslToken> = Vec::with_capacity(tokens.len());
    for (idx, tok) in tokens.iter().enumerate() {
        let prev_is_dot = idx > 0
            && matches!(
                tokens.get(idx - 1),
                Some(GlslToken::Punct(p)) if p == "."
            );
        match tok {
            GlslToken::Ident(name) if !prev_is_dot && !reserved.contains(name.as_str()) => {
                if let Some(shared) = shared_renames.get(name) {
                    mapped_tokens.push(GlslToken::Ident(shared.clone()));
                } else {
                    let obf = local_renames
                        .entry(name.clone())
                        .or_insert_with(|| {
                            let candidate = short_ident(next_local_idx);
                            next_local_idx += 1;
                            candidate
                        })
                        .clone();
                    mapped_tokens.push(GlslToken::Ident(obf));
                }
            }
            other => mapped_tokens.push(other.clone()),
        }
    }

    let mut out = String::with_capacity(src.len() / 2);
    for (idx, tok) in mapped_tokens.iter().enumerate() {
        if idx > 0 {
            let prev = &mapped_tokens[idx - 1];
            let need_space = match (prev, tok) {
                (
                    GlslToken::Ident(_) | GlslToken::Number(_),
                    GlslToken::Ident(_) | GlslToken::Number(_),
                ) => true,
                (GlslToken::Punct(a), GlslToken::Punct(b))
                    if (a.ends_with('-') && b.starts_with('-'))
                        || (a.ends_with('+') && b.starts_with('+'))
                        || (a == "/" && (b.starts_with('/') || b.starts_with('*'))) =>
                {
                    true
                }
                _ => false,
            };
            if need_space {
                out.push(' ');
            }
        }
        match tok {
            GlslToken::Ident(s) | GlslToken::Number(s) | GlslToken::Punct(s) => out.push_str(s),
        }
    }
    out
}

fn find_template_const<'a>(src: &'a str, const_name: &str) -> (usize, usize, &'a str) {
    let needle = format!("const {const_name} = `");
    let start_decl = src
        .find(&needle)
        .unwrap_or_else(|| panic!("missing shader constant {const_name} in 62_orrery.js"));
    let body_start = start_decl + needle.len();
    let body_end_rel = src[body_start..]
        .find("`;")
        .unwrap_or_else(|| panic!("unclosed shader template {const_name} in 62_orrery.js"));
    let body_end = body_start + body_end_rel;
    (start_decl, body_end + 2, &src[body_start..body_end])
}

fn obfuscate_orrery_module(src: &str) -> String {
    let reserved: BTreeSet<&'static str> = GLSL_RESERVED.iter().copied().collect();

    enum SpanAction {
        Strip,
        EmitObfuscated { const_name: String, glsl: String },
    }

    // 1. Locate shared GLSL chunk template literals so they can be expanded and stripped.
    let mut spans: Vec<(usize, usize, SpanAction)> = Vec::new();
    let mut chunks: BTreeMap<&'static str, String> = BTreeMap::new();
    for chunk_name in GLSL_CHUNK_NAMES {
        let (start, end, body) = find_template_const(src, chunk_name);
        chunks.insert(*chunk_name, body.to_string());
        spans.push((start, end, SpanAction::Strip));
    }

    // 2. Locate all 22 shader template literals, expand chunks, and collect uniform/attribute/varying decls.
    let mut uniforms = BTreeSet::new();
    let mut attributes = BTreeSet::new();
    let mut varyings = BTreeSet::new();

    for const_name in SHADER_CONST_NAMES {
        let (start, end, glsl_body) = find_template_const(src, const_name);
        let mut expanded = glsl_body.to_string();
        for (chunk_name, chunk_body) in &chunks {
            expanded = expanded.replace(&format!("${{{chunk_name}}}"), chunk_body);
        }
        assert!(
            !expanded.contains("${"),
            "unexpanded template placeholder in shader {const_name}"
        );

        let tokens = tokenize_glsl(&expanded);
        for window in tokens.windows(3) {
            if let [
                GlslToken::Ident(qual),
                GlslToken::Ident(_ty),
                GlslToken::Ident(name),
            ] = window
            {
                if reserved.contains(name.as_str()) {
                    continue;
                }
                match qual.as_str() {
                    "uniform" => {
                        uniforms.insert(name.clone());
                    }
                    "attribute" => {
                        attributes.insert(name.clone());
                    }
                    "varying" => {
                        varyings.insert(name.clone());
                    }
                    _ => {}
                }
            }
        }

        spans.push((
            start,
            end,
            SpanAction::EmitObfuscated {
                const_name: (*const_name).to_string(),
                glsl: expanded,
            },
        ));
    }

    spans.sort_by_key(|(start, _, _)| *start);
    for pair in spans.windows(2) {
        assert!(
            pair[0].1 <= pair[1].0,
            "overlapping GLSL span in 62_orrery.js"
        );
    }

    let mut shared_renames: BTreeMap<String, String> = BTreeMap::new();
    for (idx, u) in uniforms.iter().enumerate() {
        shared_renames.insert(u.clone(), format!("_u{idx}"));
    }
    for (idx, a) in attributes.iter().enumerate() {
        shared_renames.insert(a.clone(), format!("_a{idx}"));
    }
    for (idx, v) in varyings.iter().enumerate() {
        shared_renames.insert(v.clone(), format!("_v{idx}"));
    }

    let mut shader_const_renames: BTreeMap<String, String> = BTreeMap::new();
    for (idx, name) in SHADER_CONST_NAMES.iter().enumerate() {
        shader_const_renames.insert((*name).to_string(), format!("_S{idx}"));
    }

    // 3. Rebuild 62_orrery.js with minified/obfuscated GLSL templates and renamed JS uniform/attribute/shader refs.
    let mut rebuilt = String::with_capacity(src.len());
    let mut cursor = 0usize;
    for (start, end, action) in &spans {
        let js_chunk = &src[cursor..*start];
        rebuilt.push_str(&replace_js_shader_identifiers(
            js_chunk,
            &uniforms,
            &attributes,
            &shared_renames,
            &shader_const_renames,
        ));
        match action {
            SpanAction::Strip => {}
            SpanAction::EmitObfuscated { const_name, glsl } => {
                let obf_const = shader_const_renames
                    .get(const_name)
                    .expect("shader const rename");
                let obf_glsl = minify_and_obfuscate_glsl(glsl, &shared_renames, &reserved);
                rebuilt.push_str(&format!("const {obf_const}=\"{obf_glsl}\";"));
            }
        }
        cursor = *end;
    }
    rebuilt.push_str(&replace_js_shader_identifiers(
        &src[cursor..],
        &uniforms,
        &attributes,
        &shared_renames,
        &shader_const_renames,
    ));
    rebuilt
}

fn replace_js_shader_identifiers(
    js: &str,
    uniforms: &BTreeSet<String>,
    attributes: &BTreeSet<String>,
    shared_renames: &BTreeMap<String, String>,
    shader_const_renames: &BTreeMap<String, String>,
) -> String {
    // First replace quoted attribute names like `"aOrbit"` -> `"_a0"`
    let mut step1 = js.to_string();
    for attr in attributes {
        if let Some(obf) = shared_renames.get(attr) {
            step1 = step1.replace(&format!("\"{attr}\""), &format!("\"{obf}\""));
        }
    }

    // Then scan identifiers outside strings/comments and replace uniform names & shader constant names
    let bytes = step1.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        // Skip comments
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        // Copy string literals verbatim (preserving UTF-8 bytes)
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            out.push(quote);
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                out.push(c);
                i += 1;
                if c == b'\\' && i < bytes.len() {
                    out.push(bytes[i]);
                    i += 1;
                } else if c == quote {
                    break;
                }
            }
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let ident = &step1[start..i];
            if uniforms.contains(ident)
                && let Some(obf) = shared_renames.get(ident)
            {
                out.extend_from_slice(obf.as_bytes());
                continue;
            }
            if let Some(obf_const) = shader_const_renames.get(ident) {
                out.extend_from_slice(obf_const.as_bytes());
                continue;
            }
            out.extend_from_slice(ident.as_bytes());
            continue;
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8(out).expect("valid UTF-8 JS after shader identifier replacement")
}

fn can_start_js_regex(last_sig: u8, last_word: &[u8]) -> bool {
    if last_sig == 0 {
        return true;
    }
    if matches!(
        last_sig,
        b'=' | b'('
            | b'['
            | b'{'
            | b','
            | b';'
            | b':'
            | b'!'
            | b'&'
            | b'|'
            | b'?'
            | b'+'
            | b'-'
            | b'*'
            | b'%'
            | b'~'
            | b'^'
            | b'<'
            | b'>'
    ) {
        return true;
    }
    matches!(
        last_word,
        b"return"
            | b"throw"
            | b"case"
            | b"in"
            | b"of"
            | b"typeof"
            | b"void"
            | b"delete"
            | b"yield"
            | b"await"
    )
}

fn strip_js_comments_and_blank_lines(js: &str) -> String {
    let bytes = js.as_bytes();
    let mut no_comments = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    let mut last_sig: u8 = 0;
    let mut last_word: &[u8] = b"";

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            no_comments.push(quote);
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                no_comments.push(c);
                i += 1;
                if c == b'\\' && i < bytes.len() {
                    no_comments.push(bytes[i]);
                    i += 1;
                } else if c == quote {
                    break;
                }
            }
            last_sig = quote;
            last_word = b"";
            continue;
        }
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if b == b'/' && can_start_js_regex(last_sig, last_word) {
            no_comments.push(b'/');
            i += 1;
            let mut in_class = false;
            while i < bytes.len() && bytes[i] != b'\n' {
                let c = bytes[i];
                no_comments.push(c);
                i += 1;
                if c == b'\\' && i < bytes.len() {
                    no_comments.push(bytes[i]);
                    i += 1;
                } else if c == b'[' {
                    in_class = true;
                } else if c == b']' {
                    in_class = false;
                } else if c == b'/' && !in_class {
                    break;
                }
            }
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                no_comments.push(bytes[i]);
                i += 1;
            }
            last_sig = b'/';
            last_word = b"";
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let word = &bytes[start..i];
            no_comments.extend_from_slice(word);
            last_sig = bytes[i - 1];
            last_word = word;
            continue;
        }
        no_comments.push(b);
        if !b.is_ascii_whitespace() {
            last_sig = b;
            last_word = b"";
        }
        i += 1;
    }

    let decoded = String::from_utf8(no_comments).expect("valid UTF-8 JS after stripping comments");
    let mut compact = String::with_capacity(decoded.len());
    for line in decoded.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            compact.push_str(trimmed);
            compact.push('\n');
        }
    }
    compact
}
