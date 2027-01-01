#[test]
fn repeated_global_skips_are_bounded_by_repository_count_and_local_events() {
    let ids: Vec<_> = (0..256).map(|i| format!("repo{i}")).collect();
    let skip = "Global sync lock occupied; skipped\n";
    let history = "time repo0: origin OK abc verified\n";
    let later = "time repo0: origin fetch OK def\n";
    let last = "time repo1: origin fetch OK ghi\n";
    let burst = skip.repeat(850);
    let text = format!("{history}{burst}{later}{burst}{last}");
    let rows = super::group_reports(ids.iter().map(String::as_str), &text);
    assert_eq!(rows.len(), ids.len());
    assert_eq!(rows["repo255"].len(), skip.len());
    assert_eq!(rows["repo0"], format!("{history}{skip}{later}{skip}"));
    assert_eq!(rows["repo1"], format!("{skip}{last}"));
}
