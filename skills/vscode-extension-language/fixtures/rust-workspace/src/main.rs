use extension_language_fixture::WorkspaceSummary;

fn main() {
    let summary = WorkspaceSummary::new();
    println!("{}", summary.crate_name);
}
