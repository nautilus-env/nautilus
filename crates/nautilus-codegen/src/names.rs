use std::collections::HashSet;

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
