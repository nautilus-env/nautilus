use heck::{ToLowerCamelCase, ToSnakeCase};
use std::collections::{HashMap, HashSet};

pub(crate) fn snake_model_names<'a>(
    names: impl Iterator<Item = &'a str>,
) -> HashMap<&'a str, String> {
    distinct_names(names, str::to_snake_case, "_")
}

pub(crate) fn camel_model_names<'a>(
    names: impl Iterator<Item = &'a str>,
) -> HashMap<&'a str, String> {
    distinct_names(names, str::to_lower_camel_case, "")
}

fn distinct_names<'a>(
    names: impl Iterator<Item = &'a str>,
    normalize: impl Fn(&str) -> String,
    separator: &str,
) -> HashMap<&'a str, String> {
    let mut names: Vec<_> = names.map(|name| (name, normalize(name))).collect();
    names.sort_unstable_by_key(|(name, _)| *name);
    let mut occupied: HashSet<_> = names.iter().map(|(_, stem)| stem.clone()).collect();
    let mut seen = HashSet::new();
    names
        .into_iter()
        .map(|(name, stem)| {
            if seen.insert(stem.clone()) {
                return (name, stem);
            }
            let mut index = 2;
            loop {
                let candidate = format!("{stem}{separator}{index}");
                if occupied.insert(candidate.clone()) {
                    return (name, candidate);
                }
                index += 1;
            }
        })
        .collect()
}

pub(crate) fn delegate_property(
    name: String,
    reserved: &[&str],
    suffix: &str,
    other_names: impl Iterator<Item = String>,
) -> String {
    if !reserved.contains(&name.as_str()) {
        return name;
    }

    let occupied: HashSet<_> = other_names.collect();
    let stem = format!("{name}{suffix}");
    let mut candidate = stem.clone();
    let mut index = 2;
    while reserved.contains(&candidate.as_str()) || occupied.contains(&candidate) {
        candidate = format!("{stem}{index}");
        index += 1;
    }
    candidate
}
