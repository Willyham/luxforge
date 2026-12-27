//! The Select view model against synthetic owner answers: the group layout's blocks, the sources
//! panel, the query each filter and sort makes, the rows window and its bound, the selection and
//! the `browse.select` request each gesture sends, the Info panel and the status line.
use super::*;
use luxforge_core::{
    AssetId,
    catalog_types::{
        BrowseSession, CameraGroup, DayGroup, Dimensions, EventId, ExifOrientation, FacetValue,
        GroupLayout, LibraryChangeSeq, MomentRef, PositionRange, Thresholds, ViewFilter,
        ViewSelection, ViewSort,
    },
};
use std::collections::BTreeMap;

fn day(year: i32, month: u32, date: u32) -> LocalDay {
    LocalDay::from_ymd(year, month, date).unwrap()
}

fn event_source() -> ViewSource {
    ViewSource::Event {
        event_id: EventId::parse(format!("event-{}", "a".repeat(32))).unwrap(),
    }
}

fn summary(count: u32, groups: GroupLayout) -> ViewSummary {
    ViewSummary {
        paired: 0,
        copies: 0,
        revision: 7,
        query: ViewQuery::of(event_source()),
        count,
        picked: 3,
        in_catalog: 0,
        unavailable: 0,
        stacks: 0,
        collapsed: 0,
        groups,
        library_sequence: LibraryChangeSeq(1),
        index_revision: 1,
    }
}

fn burst(start: u32, len: u32, span_ms: u64) -> Moment {
    Moment {
        kind: MomentKind::Burst,
        evidence: None,
        steps_ev: Vec::new(),
        span_ms,
        start,
        len,
        picked: 0,
    }
}

fn bracket(start: u32, steps: Vec<f32>, evidence: MomentEvidence) -> Moment {
    Moment {
        kind: MomentKind::Bracket,
        evidence: Some(evidence),
        len: steps.len() as u32,
        steps_ev: steps,
        span_ms: 600,
        start,
        picked: 0,
    }
}

/// Twenty frames over two days: the first with two cameras, a burst under the first and a bracket
/// from the metadata under the second; the second day with one camera and a burst. Three frames
/// are picked: one of the first burst and a single on the first day, one of the second burst.
fn trip() -> ViewSummary {
    summary(
        20,
        GroupLayout {
            days: vec![
                DayGroup {
                    day: Some(day(2026, 9, 12)),
                    start: 0,
                    len: 12,
                    picked: 2,
                },
                DayGroup {
                    day: Some(day(2026, 9, 13)),
                    start: 12,
                    len: 8,
                    picked: 1,
                },
            ],
            cameras: vec![
                CameraGroup {
                    body: BodyKey("LEICA|Q2|1".into()),
                    label: "Leica Q2".into(),
                    start: 0,
                    len: 7,
                },
                CameraGroup {
                    body: BodyKey("NIKON|Z 8|2".into()),
                    label: "Nikon Z 8".into(),
                    start: 7,
                    len: 5,
                },
            ],
            moments: vec![
                Moment {
                    picked: 1,
                    ..burst(1, 3, 1400)
                },
                bracket(7, vec![-2.0, 0.0, 2.0], MomentEvidence::Metadata),
                Moment {
                    picked: 1,
                    ..burst(14, 2, 300)
                },
            ],
            stacks: Vec::new(),
        },
    )
}

/// A moment block, the summary's first, with no pick: a bracket of files offers Pick all.
fn moment(
    kind: MomentKind,
    title: &str,
    detail: &str,
    evidence: Option<&str>,
    frames: u32,
    collapsed: bool,
) -> Block {
    Block::Moment {
        index: 0,
        kind,
        title: title.into(),
        detail: detail.into(),
        evidence: evidence.map(Into::into),
        picked: None,
        actions: moment_actions(kind, 0, frames),
        frames,
        collapsed,
    }
}

/// `block`, the summary's moment `number`, with `picked` in its header.
fn numbered(block: Block, number: u32, picked: Option<&str>) -> Block {
    match block {
        Block::Moment {
            kind,
            title,
            detail,
            evidence,
            actions,
            frames,
            collapsed,
            ..
        } => Block::Moment {
            index: number,
            kind,
            title,
            detail,
            evidence,
            picked: picked.map(Into::into),
            actions,
            frames,
            collapsed,
        },
        other => other,
    }
}

fn heading(day: bool, title: &str, detail: &str) -> Block {
    if day {
        Block::Day {
            title: title.into(),
            detail: detail.into(),
        }
    } else {
        Block::Camera {
            title: title.into(),
            detail: detail.into(),
        }
    }
}

/// Days, cameras, a burst, a bracket with its steps and evidence, singles between them, and a
/// collapsed burst: exactly the group layout the owner answered, every item covered once.
#[test]
fn a_select_group_layout_becomes_days_cameras_moments_and_singles() {
    let trip = trip();
    let content = grid_content(&trip, &BTreeSet::from([2]));
    assert_eq!(
        content.blocks,
        vec![
            heading(
                true,
                "Saturday 12 September 2026",
                "12 photographs \u{b7} 2 picked"
            ),
            heading(false, "Leica Q2", "7"),
            Block::Singles(1),
            numbered(
                moment(
                    MomentKind::Burst,
                    "Burst",
                    "3 frames in 1.4 s",
                    None,
                    3,
                    false
                ),
                0,
                Some("1 picked")
            ),
            Block::Singles(3),
            heading(false, "Nikon Z 8", "5"),
            numbered(
                moment(
                    MomentKind::Bracket,
                    "Bracket",
                    "3 exposures \u{b7} \u{2212}2 \u{b7} 0 \u{b7} +2 EV",
                    Some("from metadata"),
                    3,
                    false
                ),
                1,
                None
            ),
            Block::Singles(2),
            heading(
                true,
                "Sunday 13 September 2026",
                "8 photographs \u{b7} 1 picked"
            ),
            Block::Singles(2),
            numbered(
                moment(
                    MomentKind::Burst,
                    "Burst",
                    "2 frames in 0.3 s",
                    None,
                    2,
                    true
                ),
                2,
                Some("1 picked")
            ),
            Block::Singles(4),
        ]
    );
    assert_eq!(content.items(), trip.count);
    // The grid names a header's action by the moment's place among its moments.
    assert_eq!(content.moment(1), Some(1));
    assert_eq!(content.moment(3), None);
    // A bracket with every frame picked offers no Pick all, and says so; over the catalog no
    // bracket does.
    let mut all = trip.clone();
    all.groups.moments[1].picked = 3;
    assert!(
        grid_content(&all, &BTreeSet::new())
            .blocks
            .iter()
            .any(|block| matches!(
                block,
                Block::Moment { index: 1, actions, picked: Some(picked), .. }
                    if picked == "3 picked"
                        && actions.iter().all(|action| !matches!(action, MomentAction::PickAll(_)))
            ))
    );
    let mut photos = trip.clone();
    photos.query = ViewQuery::of(ViewSource::AllPhotographs);
    assert!(
        grid_content(&photos, &BTreeSet::new())
            .blocks
            .iter()
            .all(|block| !matches!(
                block,
                Block::Moment { actions, .. } if !actions.is_empty()
            ))
    );
    // The bracket's frames carry their steps as footers; nothing else has one.
    assert_eq!(content.label(7), Some("\u{2212}2 EV"));
    assert_eq!(content.label(8), Some("0 EV"));
    assert_eq!(content.label(9), Some("+2 EV"));
    assert_eq!(content.label(1), None);
    // Collapsing names a burst by its index; a bracket never collapses.
    let bracket_named = grid_content(&trip, &BTreeSet::from([1]));
    assert!(bracket_named.blocks.iter().all(|block| !matches!(
        block,
        Block::Moment {
            collapsed: true,
            ..
        }
    )));
}

/// A view grouped by day alone has headings and singles; one grouped by nothing, or sorted by
/// anything but capture time, is one run of singles; a bracket measured on the previews says so.
#[test]
fn select_day_and_no_grouping_follow_the_layout_they_are_given() {
    let days = summary(
        5,
        GroupLayout {
            days: vec![
                DayGroup {
                    day: Some(day(2026, 9, 12)),
                    start: 0,
                    len: 3,
                    picked: 0,
                },
                DayGroup {
                    day: None,
                    start: 3,
                    len: 2,
                    picked: 0,
                },
            ],
            ..GroupLayout::default()
        },
    );
    assert_eq!(
        grid_content(&days, &BTreeSet::new()).blocks,
        vec![
            heading(true, "Saturday 12 September 2026", "3 photographs"),
            Block::Singles(3),
            heading(true, "Undated", "2 photographs"),
            Block::Singles(2),
        ]
    );
    let flat = summary(1000, GroupLayout::default());
    assert_eq!(
        grid_content(&flat, &BTreeSet::new()).blocks,
        vec![Block::Singles(1000)]
    );
    let previews = summary(
        4,
        GroupLayout {
            moments: vec![bracket(1, vec![-0.7, 0.0, 0.66], MomentEvidence::Previews)],
            ..GroupLayout::default()
        },
    );
    let content = grid_content(&previews, &BTreeSet::new());
    assert_eq!(
        content.blocks,
        vec![
            Block::Singles(1),
            moment(
                MomentKind::Bracket,
                "Bracket",
                "3 exposures \u{b7} \u{2212}0.7 \u{b7} 0 \u{b7} +0.7 EV",
                Some("from previews"),
                3,
                false
            ),
        ]
    );
    // An empty view has no blocks; a layout reaching past the count is cut at it.
    assert!(
        grid_content(&summary(0, GroupLayout::default()), &BTreeSet::new())
            .blocks
            .is_empty()
    );
    let cut = summary(
        3,
        GroupLayout {
            moments: vec![burst(2, 5, 900)],
            ..GroupLayout::default()
        },
    );
    assert_eq!(grid_content(&cut, &BTreeSet::new()).items(), 3);
}

/// A panorama's header: its title, its frames and span, its evidence, Pick all and the primary
/// Merge panorama for the frames a panorama merge takes, and no collapse; the Info panel's Moment
/// band and its reason. A panorama of more frames than a merge takes offers Pick all alone.
#[test]
fn a_select_panorama_moment_offers_merge_panorama() {
    use luxforge_core::catalog_types::MergeKind;
    let panorama = |start: u32, len: u32, evidence: MomentEvidence| Moment {
        kind: MomentKind::Panorama,
        evidence: Some(evidence),
        steps_ev: Vec::new(),
        span_ms: 12_000,
        start,
        len,
        picked: 0,
    };
    let view = summary(
        40,
        GroupLayout {
            moments: vec![
                panorama(1, 5, MomentEvidence::Folder),
                panorama(6, 34, MomentEvidence::Previews),
            ],
            ..GroupLayout::default()
        },
    );
    // A panorama never collapses, even when asked to.
    let content = grid_content(&view, &BTreeSet::from([0]));
    let Block::Moment {
        kind,
        title,
        detail,
        evidence,
        actions,
        collapsed,
        ..
    } = &content.blocks[1]
    else {
        panic!("{:?}", content.blocks);
    };
    assert_eq!(*kind, MomentKind::Panorama);
    assert_eq!(title, "Panorama");
    assert_eq!(detail, "5 frames in 12 s");
    assert_eq!(evidence.as_deref(), Some("from its folder"));
    assert_eq!(
        *actions,
        [
            MomentAction::PickAll(5),
            MomentAction::Merge(MergeKind::Panorama)
        ]
    );
    assert_eq!(actions[1].label(), "Merge panorama");
    assert!(actions[1].primary() && !*collapsed);
    let Block::Moment { actions, .. } = &content.blocks[2] else {
        panic!("{:?}", content.blocks);
    };
    assert_eq!(
        *actions,
        [MomentAction::PickAll(34)],
        "past the merge's 32 frames"
    );
    assert!(content.labels.is_empty(), "no exposure labels");
    assert_eq!(why(&view.groups.moments[0]), "Shot into a panorama folder");
    assert_eq!(
        why(&view.groups.moments[1]),
        "Overlapping views, measured on the previews"
    );
}

/// Each stack the view shows is a framed block of its own, its result alone while collapsed and
/// with its originals while expanded, offering the other; the grid numbers stacks with moments, so
/// a header's action finds its own block.
#[test]
fn a_select_stack_is_framed_whole_and_numbered_with_the_moments() {
    use luxforge_core::catalog_types::{MergeKind, StackExpansion, StackGroup};
    let stack = |kind, size, expansion, start, len| StackGroup {
        merge_id: serde_json::from_value(json!("merge-0123456789abcdef0123456789abcdef")).unwrap(),
        kind,
        size,
        expansion,
        start,
        len,
    };
    let view = summary(
        12,
        GroupLayout {
            moments: vec![bracket(0, vec![-2.0, 0.0, 2.0], MomentEvidence::Metadata)],
            stacks: vec![
                stack(MergeKind::Hdr, 3, StackExpansion::Collapsed, 3, 1),
                stack(MergeKind::Panorama, 5, StackExpansion::Expanded, 5, 6),
            ],
            ..GroupLayout::default()
        },
    );
    let content = grid_content(&view, &BTreeSet::new());
    let stack_block = |index, kind, title: &str, detail: &str, frames, expansion| Block::Stack {
        index,
        kind,
        title: title.into(),
        detail: detail.into(),
        frames,
        action: MomentAction::Stack(expansion),
    };
    assert_eq!(
        content.blocks[1..],
        [
            stack_block(
                0,
                MergeKind::Hdr,
                "HDR merge",
                "3 exposures",
                1,
                StackExpansion::Expanded
            ),
            Block::Singles(1),
            stack_block(
                1,
                MergeKind::Panorama,
                "Panorama merge",
                "5 photos",
                6,
                StackExpansion::Collapsed
            ),
            Block::Singles(1),
        ]
    );
    assert_eq!(content.items(), 12);
    assert_eq!(
        content.action(1, 0),
        Some((0, MomentAction::Stack(StackExpansion::Expanded)))
    );
    assert_eq!(content.action(1, 1), None);
    assert_eq!(
        MomentAction::Stack(StackExpansion::Expanded).label(),
        "Expand"
    );
    assert_eq!(
        MomentAction::Stack(StackExpansion::Collapsed).label(),
        "Collapse"
    );
    assert_eq!(
        content.action(2, 0),
        Some((1, MomentAction::Stack(StackExpansion::Collapsed)))
    );
    assert_eq!(content.moment(0), Some(0));
    assert_eq!(content.moment(1), None, "a stack is no moment");
}

#[test]
fn select_words_for_days_spans_and_steps() {
    assert_eq!(
        day_title(Some(day(2026, 9, 12))),
        "Saturday 12 September 2026"
    );
    assert_eq!(day_title(Some(day(1970, 1, 1))), "Thursday 1 January 1970");
    assert_eq!(
        day_title(Some(day(2024, 2, 29))),
        "Thursday 29 February 2024"
    );
    assert_eq!(
        dates(Some(day(2026, 9, 14)), None, false).unwrap(),
        "14 Sep"
    );
    assert_eq!(
        dates(Some(day(2026, 9, 12)), Some(day(2026, 9, 13)), false).unwrap(),
        "12\u{2013}13 Sep"
    );
    assert_eq!(
        dates(Some(day(2026, 9, 12)), Some(day(2026, 9, 13)), true).unwrap(),
        "12\u{2013}13 Sep 2026"
    );
    assert_eq!(
        dates(Some(day(2026, 9, 30)), Some(day(2026, 10, 2)), false).unwrap(),
        "30 Sep \u{2013} 2 Oct"
    );
    assert_eq!(
        dates(Some(day(2025, 12, 30)), Some(day(2026, 1, 2)), false).unwrap(),
        "30 Dec 2025 \u{2013} 2 Jan 2026"
    );
    assert_eq!(dates(None, None, true), None);
    assert_eq!(span_text(1400), "1.4 s");
    assert_eq!(span_text(300), "0.3 s");
    assert_eq!(span_text(12_400), "12 s");
    assert_eq!(span_text(65_000), "1 min 5 s");
    assert_eq!(ev_step(-2.0), "\u{2212}2");
    assert_eq!(ev_step(0.02), "0");
    assert_eq!(ev_step(1.0 / 3.0), "+0.3");
    assert_eq!(ev_step(f32::NAN), "0");
    assert_eq!(thousands(1042), "1,042");
    assert_eq!(thousands(1_000_000), "1,000,000");
    assert_eq!(photographs(1), "1 photograph");
    assert_eq!(
        exposure_text(&Exposure {
            time_s: Some(1.0 / 2000.0),
            f_number: Some(5.6),
            iso: Some(100),
            bias_ev: Some(0.7),
            focal_mm: Some(28.0),
            focal_35mm_mm: None,
        })
        .unwrap(),
        "1/2000 s \u{b7} f/5.6 \u{b7} ISO 100 \u{b7} +0.7 EV \u{b7} 28 mm"
    );
    assert_eq!(exposure_text(&Exposure::default()), None);
    assert_eq!(
        shown_path(
            Path::new("/Users/w/Pictures/Dumps"),
            Some(Path::new("/Users/w"))
        ),
        "~/Pictures/Dumps"
    );
    assert_eq!(
        shown_path(Path::new("/Volumes/CARD"), Some(Path::new("/Users/w"))),
        "/Volumes/CARD"
    );
}

fn volume(label: &str, mount: &str) -> luxforge_core::catalog_types::Volume {
    luxforge_core::catalog_types::Volume {
        id: VolumeId::parse(format!("volume-{}", label.to_lowercase().replace(' ', "-"))).unwrap(),
        mount_point: mount.into(),
        label: label.into(),
        removable: false,
        platform_id: None,
        last_seen_ms: 1,
    }
}

fn subfolders(parent: &str, names: &[&str]) -> DiskFolders {
    DiskFolders {
        path: parent.into(),
        folders: names
            .iter()
            .map(|name| luxforge_core::catalog_types::DiskFolder {
                name: (*name).into(),
                path: Path::new(parent).join(name),
            })
            .collect(),
        truncated: false,
    }
}

/// Cards list each mounted card, which reads it before viewing it; On disk lists the volumes but
/// the cards, the startup disk first with its filled dot, an offline one hollow and inert, an open
/// volume's folders under it and an open folder's under that, each read before it is viewed, and
/// Browse a folder… last; Catalog carries `catalog.info`'s counts, Missing originals' in the red.
#[test]
fn the_select_sources_panel_lists_cards_volumes_folders_and_counts() {
    use luxforge_core::catalog_types::{Card, VolumeState};
    let card = volume("NIKON Z 8", "/Volumes/NIKON Z 8");
    let startup = volume("Macintosh HD", "/");
    let offline = volume("Photos SSD", "/Volumes/Photos SSD");
    let state = SelectState {
        shown: Shown::Select,
        cards: Some(Cards {
            cards: vec![Card {
                volume: card.clone(),
                dcim: "/Volumes/NIKON Z 8/DCIM".into(),
                files: Some(612),
                cameras: vec!["NIKON Z 8".into()],
                events: None,
            }],
        }),
        volumes: Some(Volumes {
            volumes: vec![
                VolumeState {
                    volume: startup.clone(),
                    offline: false,
                    card: false,
                    startup: true,
                },
                VolumeState {
                    volume: card.clone(),
                    offline: false,
                    card: true,
                    startup: false,
                },
                VolumeState {
                    volume: offline.clone(),
                    offline: true,
                    card: false,
                    startup: false,
                },
            ],
        }),
        disk: BTreeMap::from([
            ("/".into(), subfolders("/", &["Users"])),
            ("/Users".into(), subfolders("/Users", &["w", "Shared"])),
        ]),
        open: BTreeSet::from(["/".into(), "/Users".into()]),
        counts: Some(CatalogCounts {
            photographs: 842,
            recently_developed: 6,
            removed: 4,
            removed_merges: 0,
            unavailable: 212,
            folders: 3,
            collections: 1,
            picks: 18,
            indexed_folders: 1,
            library_changes: 40,
        }),
        query: Some(ViewQuery::of(ViewSource::Folder {
            path: "/Users/w".into(),
            subfolders: true,
        })),
        ..SelectState::default()
    };
    let model = sources(&state);
    // The card, named by its volume, its camera the same name, with its listed files.
    assert_eq!(model.cards.len(), 1);
    assert_eq!(model.cards[0].name, "NIKON Z 8");
    assert_eq!(model.cards[0].secondary, None);
    assert_eq!(model.cards[0].count, Count::Total("612".into()));
    assert_eq!(
        model.cards[0].press,
        Some(SourcePress::Read(ReadSource::Card {
            volume_id: card.id.clone(),
            name: "NIKON Z 8".into()
        }))
    );
    let shape: Vec<(String, u8, Option<bool>, Option<Dot>)> = model
        .on_disk
        .iter()
        .map(|row| {
            (
                row.name.clone(),
                row.indent,
                row.disclosure.as_ref().map(|(open, _)| *open),
                row.dot,
            )
        })
        .collect();
    assert_eq!(
        shape,
        vec![
            ("Macintosh HD".into(), 0, Some(true), Some(Dot::Mounted)),
            ("Users".into(), 1, Some(true), None),
            ("w".into(), 2, Some(false), None),
            ("Shared".into(), 2, Some(false), None),
            ("Photos SSD".into(), 0, None, Some(Dot::Offline)),
            ("Browse a folder\u{2026}".into(), 0, None, None),
        ]
    );
    assert_eq!(
        model.on_disk[0].press,
        Some(SourcePress::Toggle("/".into()))
    );
    assert_eq!(
        model.on_disk[2].press,
        Some(SourcePress::Toggle("/Users/w".into()))
    );
    assert!(model.on_disk[2].selected, "the folder being viewed");
    assert!(model.on_disk[4].dimmed && model.on_disk[4].press.is_none());
    assert_eq!(
        model
            .catalog
            .iter()
            .map(|row| row.count.clone())
            .collect::<Vec<_>>(),
        vec![
            Count::Total("842".into()),
            Count::Total("6".into()),
            Count::Unavailable("212".into()),
            Count::Total("4".into()),
        ]
    );
    // What reading a source asks the index lane for, and what the status bar calls it.
    assert_eq!(
        ReadSource::Folder("/Users/w/Card dumps".into()).refresh_params(),
        json!({"source": {"kind": "folder", "path": "/Users/w/Card dumps"}})
    );
    let reading = ReadSource::Card {
        volume_id: card.id.clone(),
        name: "NIKON Z 8".into(),
    };
    assert_eq!(
        reading.refresh_params(),
        json!({"source": {"kind": "card", "volume_id": card.id}})
    );
    assert_eq!(reading.name(None), "the NIKON Z 8 card");
    // No missing original: no count on Missing originals.
    let none_missing = SelectState {
        counts: state.counts.clone().map(|counts| CatalogCounts {
            unavailable: 0,
            ..counts
        }),
        ..state.clone()
    };
    assert_eq!(sources(&none_missing).catalog[2].count, Count::None);
}

/// Before the volumes are read On disk offers the folder dialog alone and Catalog its four views;
/// a folder browsed on disk is listed and selected while it is viewed; and On disk collapses.
#[test]
fn the_select_sources_panel_lists_on_disk_and_the_catalog() {
    let state = SelectState {
        shown: Shown::Select,
        ..SelectState::default()
    };
    let model = sources(&state);
    let names = |rows: &[SourceRow]| rows.iter().map(|row| row.name.clone()).collect::<Vec<_>>();
    // Before the volumes are read On disk offers the folder dialog alone; Catalog its four views,
    // Removed dimmed, counts blank until `catalog.info` answers; no Cards heading without a card.
    assert!(model.cards.is_empty());
    assert_eq!(
        names(&model.on_disk),
        vec!["Browse a folder\u{2026}".to_owned()]
    );
    assert_eq!(model.on_disk[0].press, Some(SourcePress::BrowseFolder));
    assert_eq!(
        names(&model.catalog),
        vec![
            "All photographs".to_owned(),
            "Recently developed".into(),
            "Missing originals".into(),
            "Removed".into()
        ]
    );
    assert!(model.catalog.iter().all(|row| row.count == Count::None));
    assert_eq!(
        model
            .catalog
            .iter()
            .map(|row| row.dimmed)
            .collect::<Vec<_>>(),
        vec![false, false, false, true]
    );
    // A folder browsed on disk is listed and selected while it is viewed.
    let folder = SelectState {
        folder: Some("/Users/w/Pictures/Dumps".into()),
        query: Some(ViewQuery::of(ViewSource::Folder {
            path: "/Users/w/Pictures/Dumps".into(),
            subfolders: true,
        })),
        ..state.clone()
    };
    let model = sources(&folder);
    assert_eq!(model.on_disk[0].name, "Dumps");
    assert!(model.on_disk[0].selected);
    assert!(model.on_disk_open, "On disk starts open");
    let collapsed = SelectState {
        on_disk_open: false,
        ..folder
    };
    let model = sources(&collapsed);
    assert!(!model.on_disk_open);
    assert_eq!(
        model.on_disk[0].name, "Dumps",
        "its rows are kept, only hidden"
    );
}

/// A base query with a condition of every kind set, so a change that touched another part would
/// show.
fn base() -> ViewQuery {
    ViewQuery {
        source: event_source(),
        filter: ViewFilter {
            cameras: vec![BodyKey("LEICA|Q2|1".into())],
            kinds: vec![SourceTag::Raw],
            picked: Some(true),
            ..ViewFilter::default()
        },
        sort: ViewSort::default(),
        grouping: Grouping::Day,
        thresholds: Thresholds::default(),
    }
}

/// Every chip, segment, grouping and sort changes its own part of the query and nothing else.
#[test]
fn every_select_filter_and_sort_changes_its_own_part_of_the_query() {
    let base = base();
    let expect = |change: fn(&mut ViewQuery)| {
        let mut query = base.clone();
        change(&mut query);
        query
    };
    let cases: Vec<(QueryChange, ViewQuery)> = vec![
        (
            QueryChange::Pick(PickFilter::All),
            expect(|query| query.filter.picked = None),
        ),
        (QueryChange::Pick(PickFilter::Picked), base.clone()),
        (
            QueryChange::Pick(PickFilter::WithoutPick),
            expect(|query| {
                query.filter.picked = None;
                query.filter.without_pick = true;
            }),
        ),
        (
            QueryChange::Camera(None),
            expect(|query| query.filter.cameras.clear()),
        ),
        (
            QueryChange::Camera(Some(BodyKey("NIKON|Z 8|2".into()))),
            expect(|query| query.filter.cameras = vec![BodyKey("NIKON|Z 8|2".into())]),
        ),
        (
            QueryChange::Kind(None),
            expect(|query| query.filter.kinds.clear()),
        ),
        (
            QueryChange::Kind(Some(SourceTag::Jpeg)),
            expect(|query| query.filter.kinds = vec![SourceTag::Jpeg]),
        ),
        (
            QueryChange::Group(Grouping::DayCameraMoment),
            expect(|query| query.grouping = Grouping::DayCameraMoment),
        ),
        (
            QueryChange::Group(Grouping::None),
            expect(|query| query.grouping = Grouping::None),
        ),
        (
            QueryChange::Sort(SortKey::FileName),
            expect(|query| query.sort.key = SortKey::FileName),
        ),
    ];
    for (change, expected) in cases {
        let query = changed(&base, &change);
        assert_eq!(query, expected, "{change:?}");
        query.validate().unwrap();
        // What is sent is the whole query as fields, and nothing else.
        let params = view_params(&query);
        assert_eq!(
            params.as_object().unwrap().keys().collect::<Vec<_>>(),
            vec!["filter", "grouping", "sort", "source", "thresholds"]
        );
        assert_eq!(serde_json::from_value::<ViewQuery>(params).unwrap(), query);
    }
    // Over the catalog, the photographs are newest first and ungrouped, and a sort keeps newest
    // first except by name.
    let catalog = source_query(ViewSource::AllPhotographs);
    assert_eq!(
        catalog.sort,
        ViewSort {
            key: SortKey::CaptureTime,
            descending: true
        }
    );
    assert_eq!(catalog.grouping, Grouping::None);
    for key in sorts(false) {
        let query = changed(&catalog, &QueryChange::Sort(*key));
        assert_eq!(query.sort.descending, *key != SortKey::FileName);
        assert_eq!(query.filter, catalog.filter);
        query.validate().unwrap();
    }
    for key in sorts(true) {
        changed(&ViewQuery::of(event_source()), &QueryChange::Sort(*key))
            .validate()
            .unwrap();
    }
    assert_eq!(source_query(event_source()), ViewQuery::of(event_source()));
    assert_eq!(pick_filter(&base), PickFilter::Picked);
    // The facets asked for: the chips' and, over files, the pick counts; over the catalog, the
    // Metadata browser's columns and Kind.
    assert_eq!(
        facets_params(&base),
        json!({"source": base.source, "filter": base.filter, "facets": ["camera", "kind", "pick"]})
    );
    assert_eq!(
        facets_params(&catalog)["facets"],
        json!(["date", "place", "camera", "lens", "kind"])
    );
}

fn facet(value: &str, label: Option<&str>, count: u32) -> FacetValue {
    FacetValue {
        value: Some(value.into()),
        label: label.map(Into::into),
        count,
    }
}

/// The filter bar shows the query's conditions, the pick count from the Pick facet, and menus from
/// the facets, each item the change it makes.
#[test]
fn the_select_filter_bar_reads_its_query_and_facets() {
    let mut state = SelectState {
        shown: Shown::Select,
        query: Some(base()),
        summary: Some(summary(18, GroupLayout::default())),
        facets: Some(Facets {
            counts: BTreeMap::from([
                (
                    Facet::Camera,
                    vec![
                        facet("LEICA|Q2|1", Some("Leica Q2"), 618),
                        facet("NIKON|Z 8|2", Some("Nikon Z 8"), 424),
                    ],
                ),
                (
                    Facet::Kind,
                    vec![facet("raw", None, 1000), facet("jpeg", None, 42)],
                ),
                (
                    Facet::Pick,
                    vec![facet("picked", None, 18), facet("not-picked", None, 1024)],
                ),
            ]),
        }),
        menu: Some(SelectMenu::Camera),
        ..SelectState::default()
    };
    state.summary.as_mut().unwrap().query = base();
    let bar = filter_bar(&state);
    assert!(bar.enabled);
    assert_eq!(
        bar.pick,
        Some(PickSegments {
            selected: PickFilter::Picked,
            picked: Some("18".into())
        })
    );
    assert_eq!(bar.camera.label, "Leica Q2");
    assert!(bar.camera.set);
    let menu = bar.camera.menu.unwrap();
    assert_eq!(
        menu.iter()
            .map(|choice| (
                choice.label.as_str(),
                choice.trailing.as_deref(),
                choice.checked
            ))
            .collect::<Vec<_>>(),
        vec![
            ("All cameras", None, false),
            ("Leica Q2", Some("618"), true),
            ("Nikon Z 8", Some("424"), false),
        ]
    );
    assert_eq!(
        menu[2].change,
        Some(QueryChange::Camera(Some(BodyKey("NIKON|Z 8|2".into()))))
    );
    assert_eq!(bar.kind.label, "RAW");
    assert!(bar.kind.menu.is_none());
    assert_eq!(bar.group.as_ref().unwrap().label, "Group: Day");
    assert_eq!(bar.count, "18 photographs");
    // The kind menu counts from the facets; the group menu is the three groupings.
    state.menu = Some(SelectMenu::Kind);
    let kinds = filter_bar(&state).kind.menu.unwrap();
    assert_eq!(kinds[1].trailing.as_deref(), Some("1,000"));
    assert!(kinds[1].checked);
    state.menu = Some(SelectMenu::Group);
    let groups = filter_bar(&state).group.unwrap().menu.unwrap();
    assert_eq!(
        groups
            .iter()
            .map(|choice| choice.change.clone())
            .collect::<Vec<_>>(),
        Grouping::ALL
            .map(|grouping| Some(QueryChange::Group(grouping)))
            .to_vec()
    );
    // Without facets the camera menu says it cannot list them.
    state.facets = None;
    state.menu = Some(SelectMenu::Camera);
    let menu = filter_bar(&state).camera.menu.unwrap();
    assert_eq!(menu.last().unwrap().change, None);
    // Over the catalog there are no pick segments and no Group chip, and the strip's sorts are the
    // catalog's.
    state.query = Some(source_query(ViewSource::AllPhotographs));
    state.menu = Some(SelectMenu::Sort);
    let bar = filter_bar(&state);
    assert!(bar.pick.is_none() && bar.group.is_none());
    let strip = strip(&state);
    assert_eq!(strip.sort, "Capture time");
    assert_eq!(strip.sort_menu.unwrap().len(), 4);
    assert_eq!(strip.cell_width, CATALOG_CELL_WIDTH);
}

fn row(position: u32) -> ViewRow {
    ViewRow {
        pair: None,
        copies: Vec::new(),
        position,
        item: RowItem::File {
            file_id: FileId(i64::from(position)),
        },
        path: format!("/Users/w/Pictures/Dumps/DSC_{position:04}.NEF").into(),
        file_name: format!("DSC_{position:04}.NEF"),
        kind: SourceTag::Raw,
        dimensions: Some(Dimensions {
            width: 6048,
            height: 4024,
        }),
        orientation: None,
        capture: Some("2026-09-12T16:05:12.41+02:00".into()),
        place: Some("Konstanz".into()),
        camera: Some("Nikon Z 8".into()),
        lens: None,
        exposure: Exposure {
            time_s: Some(0.002),
            f_number: Some(8.0),
            iso: Some(64),
            ..Exposure::default()
        },
        moment: None,
        picked: false,
        developed_as: None,
        edited: false,
        folder_id: None,
        collections: Vec::new(),
        availability: FileAvailability::Available,
        preview: PreviewState::Pending,
        stack: None,
        reason: None,
    }
}

fn block(from: u32, len: u32) -> Vec<ViewRow> {
    (from..from + len).map(row).collect()
}

/// A 10,000-item view reads only the blocks near what is shown, one request at a time, keeps at
/// most its bound, drops the furthest first, ignores rows of an older revision, and does not ask
/// again for a block the owner refused.
/// A view of the same source evaluated again carries the active item's row to where the owner put
/// the active item, and, when nothing moved, its neighbours' rows, until the new revision's block
/// replaces them; a carried row is drawn but never decides a pick, and its block is still read.
#[test]
fn the_select_rows_carry_the_active_row_across_a_revision() {
    let mut rows = RowCache::default();
    rows.reset(1, 500);
    assert!(rows.answered(1, 200, block(200, 200), 200..400));

    // Nothing moved: the active row and its neighbours, at their places.
    let carried = carried_rows(&rows, Some(250), Some(250), 500);
    assert_eq!(carried.len(), 2 * CARRIED_NEIGHBOURS as usize + 1);
    assert_eq!(carried.first().unwrap().position, 250 - CARRIED_NEIGHBOURS);
    rows.reset_carrying(2, 500, carried);
    assert_eq!(rows.revision(), 2);
    assert_eq!(rows.row(250).unwrap().file_name, "DSC_0250.NEF");
    assert_eq!(rows.row(251).unwrap().file_name, "DSC_0251.NEF");
    assert!(rows.row(300).is_none(), "only the neighbours");
    assert!(rows.read(250).is_none(), "a carried row decides no pick");
    let active = SelectionModel::of(&session(2, &[(250, 1)], Some(250)), Some(2));
    assert!(pick_value(&active, &rows), "not read: P picks");
    assert!(rows.wants(200..400), "its block is still read");
    assert_eq!(rows.len(), 0);
    // The new revision's block replaces what was carried into it.
    let mut fresh = block(200, 200);
    fresh[50].picked = true;
    assert!(rows.answered(2, 200, fresh, 200..400));
    assert!(rows.read(250).unwrap().picked);
    assert!(rows.row(250).unwrap().picked);

    // The active item moved, or the view's count changed: its own row alone, where it now is.
    let carried = carried_rows(&rows, Some(250), Some(260), 500);
    assert_eq!(carried.len(), 1);
    assert_eq!(carried[0].position, 260);
    assert_eq!(carried[0].file_name, "DSC_0250.NEF");
    assert_eq!(carried_rows(&rows, Some(250), Some(250), 499).len(), 1);
    // No active item, or its row not read: nothing.
    assert!(carried_rows(&rows, None, Some(250), 500).is_empty());
    assert!(carried_rows(&rows, Some(10), Some(10), 500).is_empty());
}

#[test]
fn the_select_rows_window_reads_near_the_screen_within_its_bound() {
    assert_eq!(wanted_blocks(0..0, 100), 0..0);
    assert_eq!(wanted_blocks(4000..4150, 10_000), 20..21);
    assert_eq!(wanted_blocks(4150..4250, 10_000), 20..22);
    assert_eq!(wanted_blocks(9_990..10_400, 10_000), 49..50);
    assert_eq!(wanted_blocks(0..100_000, 10_000).len(), ROW_BLOCKS_KEPT);

    let mut rows = RowCache::default();
    rows.reset(3, 10_000);
    let request = rows.next_request(4000..4150).unwrap();
    assert_eq!(
        request,
        RowsRequest {
            revision: 3,
            from: 4000,
            count: ROW_BLOCK
        }
    );
    assert_eq!(
        rows_params(&request),
        json!({"from": 4000, "count": 200, "revision": 3})
    );
    // One in flight at a time.
    assert_eq!(rows.next_request(4000..4150), None);
    // An older revision's rows are no answer.
    assert!(!rows.answered(2, 4000, block(4000, 200), 4000..4150));
    assert_eq!(rows.in_flight(), Some(request));
    assert!(rows.wants(4000..4150));
    assert!(rows.answered(3, 4000, block(4000, 200), 4000..4150));
    assert!(!rows.wants(4000..4150), "the block is held");
    assert_eq!(rows.row(4123).unwrap().position, 4123);
    assert!(rows.row(3999).is_none());
    assert_eq!(rows.next_request(4000..4150), None, "the block is held");
    assert_eq!(rows.len(), 200);
    // The last block is short.
    let last = rows.next_request(9_990..10_000).unwrap();
    assert_eq!((last.from, last.count), (9_800, 200));
    rows.failed(3, 9_800);
    assert_eq!(
        rows.next_request(9_990..10_000),
        None,
        "a refused block is not asked again"
    );
    // Scrolling the whole view keeps at most the bound, the blocks nearest the screen.
    for block_index in 0..50u32 {
        let from = block_index * ROW_BLOCK;
        if let Some(request) = rows.next_request(from..from + 10) {
            assert!(rows.answered(
                3,
                request.from,
                block(request.from, request.count),
                from..from + 10
            ));
        }
        assert!(rows.blocks() <= ROW_BLOCKS_KEPT);
    }
    assert!(
        rows.row(48 * ROW_BLOCK).is_some(),
        "the block on screen is kept"
    );
    assert!(rows.row(0).is_none(), "the furthest block went first");
    // A view evaluated again starts over, and refused blocks may be asked for again.
    rows.reset(4, 10_000);
    assert_eq!(rows.len(), 0);
    assert_eq!(rows.next_request(9_990..10_000).unwrap().from, 9_800);
    let mut small = RowCache::default();
    small.reset(1, 30);
    assert_eq!(
        small.next_request(0..30),
        Some(RowsRequest {
            revision: 1,
            from: 0,
            count: 30
        })
    );
}

fn session(revision: u64, ranges: &[(u32, u32)], active: Option<u32>) -> BrowseSession {
    BrowseSession {
        query: None,
        revision,
        count: 20,
        stale: false,
        selection: ViewSelection {
            count: ranges.iter().map(|(_, len)| len).sum(),
            ranges: ranges
                .iter()
                .map(|&(start, len)| PositionRange { start, len })
                .collect(),
            active,
        },
        ..BrowseSession::default()
    }
}

/// The grid draws the session's selection and active item for the revision on screen, and nothing
/// for another.
#[test]
fn the_select_selection_is_the_sessions_for_the_revision_drawn() {
    let browse = session(7, &[(2, 3), (10, 1)], Some(3));
    let selection = SelectionModel::of(&browse, Some(7));
    assert_eq!(selection.ranges, vec![(2, 5), (10, 11)]);
    assert!(!selection.selected(0, 2));
    assert!(
        selection.selected(1, 2),
        "a collapsed cell with one selected frame"
    );
    assert!(selection.selected(4, 1));
    assert!(!selection.selected(5, 5));
    assert!(selection.selected(9, 3));
    assert!(!selection.selected(11, 1));
    assert!(selection.active_in(3, 1) && selection.active_in(0, 4) && !selection.active_in(4, 1));
    assert_eq!(selection.focus(), Some(3));
    assert_eq!(
        SelectionModel::of(&browse, Some(6)),
        SelectionModel::default()
    );
    assert_eq!(SelectionModel::of(&browse, None), SelectionModel::default());
}

/// Each gesture sends exactly the `browse.select` request an independent JSON client would write.
#[test]
fn every_select_gesture_sends_the_request_an_api_client_would() {
    let cases = [
        (
            SelectGesture::Only { item: 4, span: 1 },
            json!({"mode": "replace", "range": {"start": 4, "len": 1}, "active": 4, "revision": 7}),
        ),
        (
            SelectGesture::Only { item: 14, span: 2 },
            json!({"mode": "replace", "range": {"start": 14, "len": 2}, "active": 14, "revision": 7}),
        ),
        (
            SelectGesture::Toggle {
                item: 9,
                span: 1,
                adding: true,
            },
            json!({"mode": "toggle", "range": {"start": 9, "len": 1}, "active": 9, "revision": 7}),
        ),
        (
            SelectGesture::Toggle {
                item: 9,
                span: 1,
                adding: false,
            },
            json!({"mode": "toggle", "range": {"start": 9, "len": 1}, "revision": 7}),
        ),
        (
            SelectGesture::Extend {
                anchor: (12, 1),
                target: (4, 3),
            },
            json!({"mode": "replace", "range": {"start": 4, "len": 9}, "active": 4, "revision": 7}),
        ),
        (
            SelectGesture::Extend {
                anchor: (4, 1),
                target: (14, 2),
            },
            json!({"mode": "replace", "range": {"start": 4, "len": 12}, "active": 14, "revision": 7}),
        ),
        (
            SelectGesture::All,
            json!({"mode": "replace", "all": true, "revision": 7}),
        ),
        (
            SelectGesture::Nothing,
            json!({"mode": "remove", "all": true, "revision": 7}),
        ),
    ];
    for (gesture, expected) in cases {
        assert_eq!(select_params(gesture, Some(7)), expected, "{gesture:?}");
    }
    assert_eq!(
        select_params(SelectGesture::All, None),
        json!({"mode": "replace", "all": true})
    );
}

/// The Info panel: the active frame's Moment band and Metadata from its row, several selected as a
/// count, and what it says before the row is read or with nothing selected.
#[test]
fn the_select_info_panel_describes_the_active_item() {
    let mut state = SelectState {
        shown: Shown::Select,
        query: Some(ViewQuery::of(event_source())),
        summary: Some(trip()),
        home: Some("/Users/w".into()),
        ..SelectState::default()
    };
    state.rows.reset(7, 20);
    let request = state.rows.next_request(0..20).unwrap();
    let mut rows = block(0, 20);
    rows[2].moment = Some(MomentRef { index: 0, frame: 1 });
    rows[2].orientation = ExifOrientation::new(6);
    rows[2].exposure.bias_ev = Some(0.0);
    rows[8].moment = Some(MomentRef { index: 1, frame: 1 });
    rows[5].developed_as = Some(AssetId::new());
    rows[5].pair = Some(luxforge_core::catalog_types::RowPair {
        file_id: luxforge_core::catalog_types::FileId(99),
        file_name: "DSC_0005.JPG".into(),
    });
    rows[5].copies = vec![luxforge_core::catalog_types::RowCopy {
        file_id: luxforge_core::catalog_types::FileId(98),
        path: "/Users/w/Backup/Dumps/DSC_0005.NEF".into(),
    }];
    rows[2].picked = true;
    assert!(state.rows.answered(7, request.from, rows, 0..20));
    // A RAW+JPEG pair's cell says so, and a copied file's; the Info panel names its JPEG and the
    // copies' folders.
    assert!(state.rows.cell(5).unwrap().paired);
    assert!(!state.rows.cell(2).unwrap().paired);
    assert!(state.rows.cell(5).unwrap().copied);
    assert!(!state.rows.cell(2).unwrap().copied);

    let one = |state: &SelectState, active: u32| {
        info(
            state,
            &SelectionModel::of(&session(7, &[(active, 1)], Some(active)), Some(7)),
        )
    };
    let InfoModel::One(frame) = one(&state, 2) else {
        panic!("one item");
    };
    assert_eq!(frame.name, "DSC_0002.NEF");
    // Its preview is its cell's: the grid preview held for view position 2.
    assert_eq!(frame.position, 2);
    assert_eq!(frame.aspect, Some(4024.0 / 6048.0), "turned upright");
    // A picked file's Pick band says it is picked for Develop and what that means, with the view's
    // picks in Develop N.
    assert_eq!(
        frame.pick,
        Some(PickBand {
            picked: true,
            note: Some(
                "Joins the catalog when you press Develop 3. The file stays where it is.".into()
            ),
        })
    );
    assert_eq!(
        frame.moment,
        vec![
            ("Moment".to_owned(), "Burst \u{b7} frame 2 of 3".to_owned()),
            ("Why".into(), "About 0.7 s apart".into()),
            ("Frames".into(), "3 frames in 1.4 s".into()),
        ]
    );
    assert_eq!(
        frame.metadata,
        vec![
            (
                "Captured".to_owned(),
                "2026-09-12T16:05:12.41+02:00".to_owned()
            ),
            ("Place".into(), "Konstanz".into()),
            ("Camera".into(), "Nikon Z 8".into()),
            ("Exposure".into(), "1/500 s \u{b7} f/8 \u{b7} ISO 64".into()),
            ("Dimensions".into(), "4024 \u{d7} 6048 \u{b7} RAW".into()),
            ("File".into(), "DSC_0002.NEF".into()),
            ("Folder".into(), "~/Pictures/Dumps".into()),
        ]
    );
    let InfoModel::One(bracket_frame) = one(&state, 8) else {
        panic!("one item");
    };
    assert_eq!(
        bracket_frame.moment[1].1,
        "Exposure steps, from the metadata"
    );
    let InfoModel::One(single) = one(&state, 5) else {
        panic!("one item");
    };
    assert!(single.moment.is_empty());
    assert!(
        single
            .metadata
            .contains(&("With JPEG".to_owned(), "DSC_0005.JPG".to_owned()))
    );
    assert!(
        single
            .metadata
            .contains(&("Also in".to_owned(), "~/Backup/Dumps".to_owned()))
    );
    assert_eq!(
        single.pick,
        Some(PickBand {
            picked: false,
            note: None
        })
    );
    assert_eq!(
        single.metadata.last().unwrap(),
        &("Catalog".to_owned(), "In the catalog".to_owned())
    );
    assert_eq!(
        info(
            &state,
            &SelectionModel::of(&session(7, &[(0, 5)], Some(2)), Some(7))
        ),
        InfoModel::Several {
            count: "5 selected".into(),
            active: Some("DSC_0002.NEF".into())
        }
    );
    assert_eq!(info(&state, &SelectionModel::default()), InfoModel::Nothing);
    state.rows.reset(7, 20);
    assert_eq!(one(&state, 2), InfoModel::Reading);
}

/// The title names the view and sums it up; the status line counts it; Develop N counts the picks
/// in view; with Develop shown nothing is derived.
#[test]
fn the_select_title_and_status_line_sum_up_the_view() {
    let source = ViewSource::Folder {
        path: "/Users/w/Pictures/Dumps".into(),
        subfolders: true,
    };
    let mut state = SelectState {
        shown: Shown::Select,
        query: Some(ViewQuery::of(source.clone())),
        home: Some("/Users/w".into()),
        ..SelectState::default()
    };
    // Before the view is read: the folder's name and where it is, and the centre says it is
    // reading.
    let model = model(&state, &BrowseSession::default(), "Ready", Some(1), false);
    assert_eq!(model.title.name, "Dumps");
    assert_eq!(model.title.summary, "~/Pictures/Dumps");
    assert_eq!(model.title.picks, 0);
    assert_eq!(model.note.as_deref(), Some("Reading the view\u{2026}"));
    assert_eq!(model.status.line, "Camera previews \u{b7} auto-organized");
    assert_eq!(model.status.clients, "1 agent connected");
    assert!(model.status.agents_connected);
    // Once read: the view's count and picks.
    let mut read = trip();
    read.query = ViewQuery::of(source);
    read.count = 1040;
    read.picked = 18;
    state.summary = Some(read);
    let model = super::model(&state, &session(7, &[(0, 2)], Some(0)), "", None, false);
    assert_eq!(
        model.title.summary,
        "1,040 photographs \u{b7} ~/Pictures/Dumps"
    );
    assert_eq!(model.title.picks, 18);
    assert_eq!(model.note, None);
    assert_eq!(
        model.status.line,
        "Camera previews \u{b7} auto-organized \u{b7} 1,040 in view \u{b7} 18 picked"
    );
    assert_eq!(model.selection.count, 2);
    // Over the catalog: developed photographs, counted as selected, and no picks.
    let mut catalog = summary(9, GroupLayout::default());
    catalog.query = source_query(ViewSource::AllPhotographs);
    state.query = Some(catalog.query.clone());
    state.summary = Some(catalog);
    let model = super::model(&state, &session(7, &[(0, 5)], Some(0)), "", None, false);
    assert_eq!(model.title.name, "All photographs");
    assert_eq!(model.title.summary, "9 developed photographs");
    assert_eq!(model.title.picks, 0);
    assert_eq!(model.status.line, "9 in view \u{b7} 5 selected");
    assert!(model.catalog_cells);
    // Nothing chosen yet; and Develop shown derives nothing.
    state.query = None;
    let model = super::model(&state, &BrowseSession::default(), "", None, false);
    assert_eq!(
        model.note.as_deref(),
        Some("Choose a card, a folder on disk or a catalog view")
    );
    assert!(!model.filter.enabled && !model.strip.enabled);
    state.shown = Shown::Develop;
    assert_eq!(
        super::model(&state, &BrowseSession::default(), "", None, false),
        SelectModel::default()
    );
}

/// `S` finds the burst an item is a frame of, and nothing for a bracket or a single; the size
/// slider keeps its range and step per preset.
#[test]
fn select_bursts_and_cell_widths() {
    let mut state = SelectState {
        summary: Some(trip()),
        ..SelectState::default()
    };
    assert_eq!(state.burst_of(1), Some(0));
    assert_eq!(state.burst_of(3), Some(0));
    assert_eq!(state.burst_of(4), None);
    assert_eq!(state.burst_of(8), None, "a bracket");
    assert_eq!(state.burst_of(15), Some(2));
    assert_eq!(state.cell_width(), FILES_CELL_WIDTH);
    state.set_cell_width(201.0);
    assert_eq!(state.files_cell_width, 200.0);
    state.set_cell_width(10_000.0);
    assert_eq!(state.cell_width(), CELL_WIDTH_MAX);
    state.query = Some(source_query(ViewSource::AllPhotographs));
    assert_eq!(state.cell_width(), CATALOG_CELL_WIDTH);
    state.set_cell_width(0.0);
    assert_eq!(state.catalog_cell_width, CELL_WIDTH_MIN);
    assert_eq!(state.files_cell_width, CELL_WIDTH_MAX);
    assert_eq!(clamp_cell_width(f32::NAN), FILES_CELL_WIDTH);
}

/// `P` clears only a selection the desktop has read whole and every one picked, and otherwise
/// picks; each library gesture sends exactly what an agent would; a change says its label with the
/// key that takes it back; a refused undo names the first item that changed; the loupe moves on to
/// the next moment; a collapsed burst shows its pick; Pick all names its frames' files.
#[test]
fn select_picking_decides_sends_and_says_what_an_agent_sees() {
    let mut rows = RowCache::default();
    rows.reset(7, 20);
    let request = rows.next_request(0..20).unwrap();
    let mut read = block(0, 20);
    read[3].picked = true;
    read[4].picked = true;
    read[15].picked = true;
    assert!(rows.answered(7, request.from, read, 0..20));
    let selecting = |ranges: &[(u32, u32)]| {
        SelectionModel::of(&session(7, ranges, ranges.first().map(|r| r.0)), Some(7))
    };
    assert!(
        !pick_value(&selecting(&[(3, 2)]), &rows),
        "both picked: clear"
    );
    assert!(
        pick_value(&selecting(&[(3, 3)]), &rows),
        "one not picked: pick"
    );
    assert!(pick_value(&selecting(&[(0, 1)]), &rows));
    assert!(pick_value(&SelectionModel::default(), &rows));
    assert!(
        pick_value(&selecting(&[(15, 1), (40, 1)]), &rows),
        "an unread row may not be picked: pick"
    );

    let mutation = MutationRequest {
        request_id: "desktop-1-7".into(),
        actor: "desktop".into(),
    };
    assert_eq!(
        pick_params(&Targets::Selection, true, &mutation),
        json!({
            "targets": {"kind": "selection"},
            "picked": true,
            "mutation": {"request_id": "desktop-1-7", "actor": "desktop"},
        })
    );
    assert_eq!(
        pick_params(
            &Targets::Files {
                file_ids: frame_files(&rows, 7, 3).unwrap()
            },
            true,
            &mutation
        ),
        json!({
            "targets": {"kind": "files", "file_ids": [7, 8, 9]},
            "picked": true,
            "mutation": {"request_id": "desktop-1-7", "actor": "desktop"},
        })
    );
    assert_eq!(frame_files(&rows, 18, 4), None, "a frame not read yet");
    assert_eq!(
        library_params(&mutation),
        json!({"mutation": {"request_id": "desktop-1-7", "actor": "desktop"}})
    );
    assert_eq!(journal_params(12), json!({"after": 11, "limit": 1}));

    let change = |label: &str, undoes: Option<u64>, redoes: Option<u64>| LibraryChange {
        sequence: LibraryChangeSeq(12),
        actor: "desktop".into(),
        request_id: "desktop-1-7".into(),
        method: "pick.set".into(),
        label: label.into(),
        time_ms: 1,
        item_count: 1,
        undoes: undoes.map(LibraryChangeSeq),
        redoes: redoes.map(LibraryChangeSeq),
        undone_by: None,
    };
    assert_eq!(
        change_text(&change("Picked DSC_0412.NEF", None, None)),
        "Picked DSC_0412.NEF \u{b7} Undo \u{2318}Z"
    );
    assert_eq!(
        change_text(&change("Undo Picked DSC_0412.NEF", Some(11), None)),
        "Undid Picked DSC_0412.NEF \u{b7} Redo \u{21e7}\u{2318}Z"
    );
    assert_eq!(
        change_text(&change("Redo Picked DSC_0412.NEF", None, Some(11))),
        "Redid Picked DSC_0412.NEF \u{b7} Undo \u{2318}Z"
    );
    assert_eq!(
        refusal_text(
            LibraryGesture::Undo,
            Some(&json!({
                "items": [{"kind": "pick", "path": "/Volumes/NIKON Z 8/DCIM/DSC_0412.NEF"}],
                "count": 3,
            })),
            |_| None,
        )
        .as_deref(),
        Some("Could not undo: DSC_0412.NEF and 2 other items changed since")
    );
    assert_eq!(refusal_text(LibraryGesture::Redo, None, |_| None), None);
    assert_eq!(LibraryGesture::Undo.nothing(), "Nothing to undo");
    assert_eq!(LibraryGesture::Redo.method(), "library.redo");

    // A collapsed burst shows its first pick; one with no pick read shows its first frame.
    assert_eq!(rows.shown(14, 2), 15);
    assert_eq!(rows.shown(2, 3), 3);
    assert_eq!(rows.shown(0, 3), 0);
    assert_eq!(rows.shown(3, 1), 3);
}

fn indexed(
    path: &str,
    files: Option<u32>,
    offline: bool,
) -> luxforge_core::catalog_types::IndexedFolderState {
    luxforge_core::catalog_types::IndexedFolderState {
        folder: luxforge_core::catalog_types::IndexedFolder {
            path: path.into(),
            volume_id: volume("Photos SSD", "/Volumes/Photos SSD").id,
            added_ms: 1,
            actor: "desktop".into(),
        },
        offline,
        files,
        listed_ms: files.map(|_| 2),
        watching: !offline,
        unwatched: offline.then(|| "offline".to_owned()),
        stale: false,
    }
}

/// The indexed folders are listed under On disk, each by its name with what its last listing found
/// and its state — listing while this desktop's first listing runs, offline (hollow, dimmed), stale,
/// or why it is not watched — pressed to view it with its subfolders and right-clicked for Remove
/// from indexed folders…, which asks first; the folder Browse a folder… chose is not listed twice;
/// and the requests are what an agent writes.
#[test]
fn the_select_sources_panel_lists_the_indexed_folders_with_their_state() {
    let mut pictures = indexed("/Users/w/Pictures", Some(1042), false);
    let mut dumps = indexed("/Users/w/Card dumps", None, false);
    dumps.watching = false;
    dumps.unwatched = Some("not watched yet".into());
    let archive = indexed("/Volumes/SSD/Archive", Some(12_408), true);
    let mut state = SelectState {
        shown: Shown::Select,
        home: Some("/Users/w".into()),
        indexed: Some(IndexFolders {
            folders: vec![pictures.clone(), dumps.clone(), archive.clone()],
        }),
        folder: Some("/Users/w/Pictures".into()),
        query: Some(ViewQuery::of(ViewSource::Folder {
            path: "/Users/w/Pictures".into(),
            subfolders: true,
        })),
        ..SelectState::default()
    };
    let model = sources(&state);
    type Shape = (String, Option<String>, Count, Option<Dot>, bool, bool);
    let shape: Vec<Shape> = model
        .indexed
        .iter()
        .map(|row| {
            (
                row.name.clone(),
                row.secondary.clone(),
                row.count.clone(),
                row.dot,
                row.dimmed,
                row.selected,
            )
        })
        .collect();
    assert_eq!(
        shape,
        vec![
            (
                "Pictures".into(),
                None,
                Count::Total("1,042".into()),
                None,
                false,
                true
            ),
            (
                "Card dumps".into(),
                Some("not watched yet".into()),
                Count::None,
                None,
                false,
                false
            ),
            (
                "Archive".into(),
                Some("offline".into()),
                Count::Total("12,408".into()),
                Some(Dot::Offline),
                true,
                false
            ),
        ]
    );
    assert_eq!(
        model.indexed[0].press,
        Some(SourcePress::View(ViewSource::Folder {
            path: "/Users/w/Pictures".into(),
            subfolders: true
        }))
    );
    assert_eq!(
        model.indexed[0].context,
        Some(SourcePress::Menu(Some("/Users/w/Pictures".into())))
    );
    assert_eq!(model.indexed[0].menu, None);
    // The folder being viewed is an indexed one: On disk does not list it again.
    assert!(
        model.on_disk.iter().all(|row| row.name != "Pictures"),
        "{:?}",
        model.on_disk
    );
    // Stale, and listing while this desktop's first listing of it runs.
    pictures.stale = true;
    state.indexed = Some(IndexFolders {
        folders: vec![pictures, dumps, archive],
    });
    state.adding = Some("/Users/w/Card dumps".into());
    let model = sources(&state);
    assert_eq!(model.indexed[0].secondary.as_deref(), Some("stale"));
    assert_eq!(
        model.indexed[1].secondary.as_deref(),
        Some("listing\u{2026}")
    );
    // The row's menu, then its confirmation.
    state.indexed_menu = Some("/Users/w/Card dumps".into());
    let menu = sources(&state).indexed[1].menu.clone().unwrap();
    assert_eq!(
        menu,
        vec![RowChoice {
            label: "Remove from indexed folders\u{2026}".into(),
            press: Some(SourcePress::Forget("/Users/w/Card dumps".into())),
            reason: None,
        }]
    );
    assert_eq!(forget_sheet(&state), None);
    state.forget = Some("/Users/w/Card dumps".into());
    let sheet = forget_sheet(&state).unwrap();
    assert_eq!(sheet.title, "Remove Card dumps from indexed folders?");
    assert!(sheet.note.starts_with("~/Card dumps is no longer indexed"));
    assert!(sheet.note.contains("Nothing on disk changes"));
    assert_eq!(sheet.confirm, "Remove");
    // What Add a folder… and Remove from indexed folders… send, as an agent writes them.
    let mutation = MutationRequest {
        request_id: "request-test".into(),
        actor: "desktop".into(),
    };
    assert_eq!(
        folder_params(Path::new("/Users/w/Card dumps"), &mutation),
        json!({"path": "/Users/w/Card dumps", "mutation": {"request_id": "request-test", "actor": "desktop"}})
    );
    assert_eq!(LibraryGesture::AddFolder.method(), "index.add-folder");
    assert_eq!(LibraryGesture::RemoveFolder.method(), "index.remove-folder");
}

fn card(
    label: &str,
    files: Option<u32>,
    events: Option<u32>,
) -> luxforge_core::catalog_types::Card {
    let volume = volume(label, &format!("/Volumes/{label}"));
    luxforge_core::catalog_types::Card {
        dcim: volume.mount_point.join("DCIM"),
        volume,
        files,
        cameras: vec!["NIKON Z 8".into()],
        events,
    }
}

/// A card that was not in the previous `card.list` answer was connected while Luxforge ran: its
/// notice offers it, saying what its listing found once it has been listed, until it is browsed,
/// dismissed or taken out. The cards of the first answer were there before and get none.
#[test]
fn a_card_connected_while_select_runs_is_offered_by_its_notice() {
    let mut state = SelectState {
        shown: Shown::Select,
        ..SelectState::default()
    };
    let before = card("NIKON Z 6", Some(40), Some(1));
    state.take_cards(Cards {
        cards: vec![before.clone()],
    });
    assert_eq!(
        state.card_notice, None,
        "a card there before is not offered"
    );
    assert_eq!(card_notice(&state), None);
    // Connected: not listed yet, then listed.
    let new = card("UNTITLED CARD", None, None);
    state.take_cards(Cards {
        cards: vec![before.clone(), new.clone()],
    });
    assert_eq!(
        state.card_notice,
        Some(Connected::Card(new.volume.id.clone()))
    );
    let notice = card_notice(&state).unwrap();
    assert_eq!(notice.title, "NIKON Z 8 card connected");
    assert_eq!(notice.body, "Not read yet. Nothing is copied or changed.");
    assert_eq!(
        notice.browse,
        Some(ReadSource::Card {
            volume_id: new.volume.id.clone(),
            name: "UNTITLED CARD".into()
        })
    );
    let listed = card("UNTITLED CARD", Some(612), Some(3));
    state.take_cards(Cards {
        cards: vec![before.clone(), listed],
    });
    assert_eq!(
        card_notice(&state).unwrap().body,
        "612 photographs. Nothing is copied or changed."
    );
    // Taken out: the notice goes with it.
    state.take_cards(Cards {
        cards: vec![before],
    });
    assert_eq!(state.card_notice, None);
}

/// A card shown is offered to be copied as a device is, by its volume's name, and `card.sync` is
/// what the button sends: everything; what the filter shows; or the selection, which wins. The
/// notice of a card just connected offers everything, and a card taken out offers nothing.
#[test]
fn card_copy_offers_everything_the_filter_or_the_selection() {
    use crate::state::{
        long_work::LongWorkState,
        select_copy_all::{CopyAllModel, copy_request, derive, offer_label},
    };
    let mut state = SelectState {
        shown: Shown::Select,
        ..SelectState::default()
    };
    state.take_cards(Cards::default());
    let untitled = card("UNTITLED CARD", Some(612), None);
    state.take_cards(Cards {
        cards: vec![untitled.clone()],
    });
    let volume = untitled.volume.id.clone();
    let read = ReadSource::Card {
        volume_id: volume.clone(),
        name: "UNTITLED CARD".into(),
    };
    assert_eq!(card_notice(&state).unwrap().copy_all, Some(read));

    // The button's label and the request it sends, over this filter and selection.
    let offered = |state: &mut SelectState, kinds: Vec<SourceTag>, selected: u32| {
        let mut query = ViewQuery::of(ViewSource::Card {
            volume_id: volume.clone(),
        });
        query.filter.kinds = kinds;
        state.query = Some(query.clone());
        state.summary = Some(ViewSummary {
            query,
            ..summary(306, GroupLayout::default())
        });
        let selection = SelectionModel {
            count: selected,
            ..SelectionModel::default()
        };
        match derive(state, &selection, &LongWorkState::default()) {
            Some(CopyAllModel::Offer {
                source,
                name,
                narrowed,
            }) => {
                assert_eq!(name, "UNTITLED CARD");
                let targets = narrowed.as_ref().map(|narrowed| &narrowed.targets);
                let (method, params) = copy_request(&source, Path::new("/Backup"), targets);
                assert_eq!(method, "card.sync");
                Some((offer_label(narrowed.as_ref()), params))
            }
            _ => None,
        }
    };
    assert_eq!(
        offered(&mut state, Vec::new(), 0),
        Some((
            "Copy all to folder\u{2026}".into(),
            json!({"volume_id": volume, "folder": "/Backup"})
        ))
    );
    assert_eq!(
        offered(&mut state, vec![SourceTag::Raw], 0),
        Some((
            "Copy 306 selected to folder\u{2026}".into(),
            json!({"volume_id": volume, "folder": "/Backup", "targets": {"kind": "view"}})
        ))
    );
    assert_eq!(
        offered(&mut state, vec![SourceTag::Raw], 2),
        Some((
            "Copy 2 selected to folder\u{2026}".into(),
            json!({"volume_id": volume, "folder": "/Backup", "targets": {"kind": "selection"}})
        ))
    );
    state.take_cards(Cards::default());
    assert_eq!(offered(&mut state, Vec::new(), 0), None);
}

/// A photograph sent back says its file is picked again, not that Cmd+Z takes it back; a refusal
/// naming a photograph sent back, or one that cannot be, says the core's own reason.
#[test]
fn a_send_back_is_said_as_the_core_records_and_refuses_it() {
    let change = LibraryChange {
        sequence: LibraryChangeSeq(9),
        actor: "desktop".into(),
        request_id: "request-1".into(),
        method: "asset.send-back".into(),
        label: "Sent back DSC_0412.JPG".into(),
        time_ms: 1,
        item_count: 2,
        undoes: None,
        redoes: None,
        undone_by: None,
    };
    assert_eq!(
        change_text(&change),
        "Sent back DSC_0412.JPG \u{b7} its file is picked again"
    );
    let data =
        json!({"items": [{"kind": "developed-asset", "asset_id": AssetId::new()}], "count": 1});
    assert_eq!(
        refusal_text(LibraryGesture::Undo, Some(&data), |_| None),
        None
    );
}

/// `P` on a merge's result picks nothing, not its originals either: the result joined the catalog
/// when it was made, which its cell and a toast over the grid say. Beside files it names what
/// stopped the pick; a selection of files alone has no toast.
#[test]
fn a_pick_of_a_merge_result_picks_nothing_and_says_it_is_in_the_catalog() {
    use luxforge_core::catalog_types::{MergeKind, RowStack, StackExpansion, StackRole};
    let mut rows = RowCache::default();
    rows.reset(7, 20);
    let request = rows.next_request(0..20).unwrap();
    let mut read = block(0, 20);
    read[5].item = RowItem::Photo {
        asset_id: AssetId::new(),
    };
    read[5].stack = Some(RowStack {
        merge_id: serde_json::from_value(json!("merge-0123456789abcdef0123456789abcdef")).unwrap(),
        kind: MergeKind::Hdr,
        role: StackRole::Leader,
        size: 3,
        collapsed: 3,
        expansion: Some(StackExpansion::Collapsed),
        ordinal: None,
        offset_ev: None,
        outside_filter: false,
    });
    assert!(rows.answered(7, request.from, read, 0..20));
    assert!(
        rows.cell(5).unwrap().in_catalog,
        "the result is in the catalog"
    );
    assert!(!rows.cell(4).unwrap().in_catalog);
    let selecting = |ranges: &[(u32, u32)]| {
        SelectionModel::of(&session(7, ranges, ranges.first().map(|r| r.0)), Some(7))
    };

    assert_eq!(
        pick_toast(&selecting(&[(5, 1)]), &rows),
        Some(PickToast {
            title: "This HDR merge is already in the catalog".into(),
            body: "A merge joins the catalog when it is made, so it needs no pick.".into(),
        })
    );
    assert_eq!(
        pick_toast(&selecting(&[(3, 4)]), &rows),
        Some(PickToast {
            title: "Nothing picked".into(),
            body: "The selection includes an HDR merge, which is already in the catalog. \
                   Select only files to pick them."
                .into(),
        })
    );
    assert_eq!(
        pick_toast(&selecting(&[(0, 5)]), &rows),
        None,
        "files alone"
    );
    assert_eq!(
        catalog_toast(None, true, 2).title,
        "These are already in the catalog"
    );
    assert_eq!(
        catalog_toast(Some(MergeKind::Panorama), true, 1).title,
        "This panorama merge is already in the catalog"
    );
}

fn connected(
    name: &str,
    kind: ConnectedKind,
    state: ConnectedState,
    files: Option<u32>,
) -> ConnectedDevice {
    let id = DeviceKey::parse(&format!(
        "{:0>32x}",
        name.len() as u64 * 7919 + name.as_bytes()[0] as u64
    ))
    .unwrap();
    ConnectedDevice {
        device: luxforge_core::catalog_types::DeviceSummary {
            id,
            name: name.into(),
            kind,
        },
        state,
        part_reads: Some(true),
        readable: matches!(state, ConnectedState::Ready | ConnectedState::Listing),
        listing_complete: true,
        files,
        cameras: Vec::new(),
        hidden: None,
        link: None,
    }
}

fn device_list(devices: Vec<ConnectedDevice>) -> Option<DeviceList> {
    Some(DeviceList {
        supported: true,
        devices,
    })
}

/// Each device state's row in Cameras and cards: a ready camera by its name with its count and
/// pressable; listing says so; a locked phone and a locked camera say what stands in the way and
/// cannot be pressed; an unavailable device is dimmed; a device without part reads says it reads
/// whole files. A phone is drawn with the card's icon.
#[test]
fn connected_camera_rows_say_each_state() {
    let mut state = SelectState {
        shown: Shown::Select,
        ..SelectState::default()
    };
    let ready = connected(
        "X100VI",
        ConnectedKind::Camera,
        ConnectedState::Ready,
        Some(1240),
    );
    let listing = connected("Z6", ConnectedKind::Camera, ConnectedState::Listing, None);
    let phone = connected("iPhone", ConnectedKind::Phone, ConnectedState::Locked, None);
    let camera = connected("EOS R", ConnectedKind::Camera, ConnectedState::Locked, None);
    let gone = connected(
        "GR III",
        ConnectedKind::Camera,
        ConnectedState::Unavailable,
        Some(3),
    );
    let mut whole = connected(
        "A7 IV",
        ConnectedKind::Camera,
        ConnectedState::Ready,
        Some(2),
    );
    whole.part_reads = Some(false);
    state.take_devices(device_list(vec![
        ready.clone(),
        listing,
        phone,
        camera,
        gone,
        whole,
    ]));
    let rows = sources(&state).cards;
    let by = |name: &str| rows.iter().find(|row| row.name == name).unwrap().clone();
    let row = by("X100VI");
    assert_eq!(
        (
            row.icon,
            row.count.clone(),
            row.secondary.clone(),
            row.dimmed
        ),
        (
            SourceIcon::Camera,
            Count::Total("1,240".into()),
            None,
            false
        )
    );
    assert_eq!(
        row.press,
        Some(SourcePress::Read(ReadSource::Device {
            device_id: ready.device.id,
            name: "X100VI".into()
        }))
    );
    assert_eq!(by("Z6").secondary.as_deref(), Some("listing\u{2026}"));
    assert!(
        by("Z6").press.is_some(),
        "a listing device is read as a card is"
    );
    let row = by("iPhone");
    assert_eq!(row.icon, SourceIcon::Phone);
    assert_eq!(
        (row.secondary.as_deref(), row.press.clone()),
        (Some("Unlock iPhone and trust this Mac"), None)
    );
    let row = by("EOS R");
    assert_eq!(
        (row.secondary.as_deref(), row.press.clone()),
        (Some("EOS R is locked"), None)
    );
    assert!(by("GR III").dimmed);
    assert_eq!(by("GR III").press, None);
    assert_eq!(
        by("A7 IV").secondary.as_deref(),
        Some("reading whole files")
    );
    // No device answer: no rows.
    state.take_devices(None);
    assert!(sources(&state).cards.is_empty());
}

/// A camera held to USB 2 by its cable says so in its notice, and in the status bar and the
/// copy's tooltip while it is copied; one linked at full speed says nothing.
#[test]
fn connected_camera_on_a_slow_cable_says_so() {
    use crate::state::select_copy_all::{CopyAll, CopyAllModel, derive};
    use luxforge_core::catalog_types::ConnectedLink;
    let sentence = "X100VI is connected at USB 2 speed. A USB 3 cable plugged directly into this \
                    Mac may copy several times faster.";
    let mut state = SelectState {
        shown: Shown::Select,
        ..SelectState::default()
    };
    state.take_devices(device_list(Vec::new()));
    let mut device = connected(
        "X100VI",
        ConnectedKind::Camera,
        ConnectedState::Ready,
        Some(12),
    );
    let id = device.device.id;
    device.link = Some(ConnectedLink {
        mbit_per_s: 480,
        slow: true,
    });
    state.take_devices(device_list(vec![device.clone()]));
    assert_eq!(
        card_notice(&state).unwrap().body,
        format!("12 photographs. Nothing is copied or changed. {sentence}")
    );
    let line = |state: &SelectState| status_line(state, &SelectionModel::default());
    assert!(!line(&state).contains("USB"), "only while copying");
    state.copying.insert(
        Connected::Device(id),
        CopyAll {
            name: "X100VI".into(),
            folder: "/Volumes/Backup".into(),
            job: None,
        },
    );
    let tooltip = |state: &SelectState| match derive(
        state,
        &SelectionModel::default(),
        &Default::default(),
    ) {
        Some(CopyAllModel::Running { tooltip, .. }) => tooltip,
        other => panic!("{other:?}"),
    };
    assert_eq!(line(&state), sentence);
    assert_eq!(
        tooltip(&state),
        format!("X100VI to /Volumes/Backup. {sentence}")
    );
    device.link = Some(ConnectedLink {
        mbit_per_s: 10_000,
        slow: false,
    });
    state.take_devices(device_list(vec![device]));
    assert!(!line(&state).contains("USB"));
    assert_eq!(tooltip(&state), "X100VI to /Volumes/Backup");
    assert!(!card_notice(&state).unwrap().body.contains("USB"));
}

/// A camera whose card is still being read says how many photographs it has so far, on its row, in
/// its notice and in its view, and is browsed from the first of them; before that it is not
/// pressable and says it is finding them, though everything on it can be copied already.
#[test]
fn connected_camera_still_being_read_shows_its_growing_count() {
    let mut state = SelectState {
        shown: Shown::Select,
        ..SelectState::default()
    };
    state.take_devices(device_list(Vec::new()));
    let mut device = connected(
        "X100VI",
        ConnectedKind::Camera,
        ConnectedState::Listing,
        None,
    );
    device.listing_complete = false;
    device.readable = false;
    let id = device.device.id;
    state.take_devices(device_list(vec![device.clone()]));
    let row = sources(&state).cards[0].clone();
    assert_eq!(
        (row.secondary.as_deref(), row.press),
        (Some("finding photographs\u{2026}"), None)
    );
    let notice = card_notice(&state).unwrap();
    assert_eq!(
        notice.body,
        "Finding photographs\u{2026} Nothing is copied or changed."
    );
    assert_eq!(notice.browse, None);
    assert!(notice.copy_all.is_some());

    device.readable = true;
    device.files = Some(1420);
    state.take_devices(device_list(vec![device]));
    let row = sources(&state).cards[0].clone();
    assert_eq!(
        row.secondary.as_deref(),
        Some("1,420 photographs so far\u{2026}")
    );
    assert_eq!(row.count, Count::None, "the count is said once");
    assert!(row.press.is_some());
    let notice = card_notice(&state).unwrap();
    assert_eq!(
        notice.body,
        "1,420 photographs so far\u{2026} Nothing is copied or changed."
    );
    assert!(notice.browse.is_some());
    let query = ViewQuery::of(ViewSource::Device { device_id: id });
    state.query = Some(query.clone());
    state.summary = Some(ViewSummary {
        query,
        ..summary(0, GroupLayout::default())
    });
    assert!(
        title(&state)
            .summary
            .contains("more are being found\u{2026}")
    );
    assert_eq!(
        note(&state).as_deref(),
        Some("Photographs appear here as they are found")
    );
}

/// A device in a later answer than the first was connected while Luxforge ran and gets the
/// notice, counted once listed; it leaves with the device.
#[test]
fn connected_camera_notice_offers_a_device_connected_later() {
    let mut state = SelectState {
        shown: Shown::Select,
        ..SelectState::default()
    };
    state.take_devices(device_list(Vec::new()));
    assert_eq!(card_notice(&state), None);
    let listing = connected(
        "X100VI",
        ConnectedKind::Camera,
        ConnectedState::Listing,
        None,
    );
    state.take_devices(device_list(vec![listing.clone()]));
    assert_eq!(
        state.card_notice,
        Some(Connected::Device(listing.device.id))
    );
    let notice = card_notice(&state).unwrap();
    assert_eq!(notice.title, "X100VI connected");
    assert_eq!(notice.body, "Not read yet. Nothing is copied or changed.");
    let ready = ConnectedDevice {
        state: ConnectedState::Ready,
        files: Some(1240),
        ..listing.clone()
    };
    state.take_devices(device_list(vec![ready]));
    let notice = card_notice(&state).unwrap();
    assert_eq!(
        notice.body,
        "1,240 photographs. Nothing is copied or changed."
    );
    assert_eq!(
        notice.browse,
        Some(ReadSource::Device {
            device_id: listing.device.id,
            name: "X100VI".into()
        })
    );
    state.take_devices(device_list(Vec::new()));
    assert_eq!(state.card_notice, None, "the notice leaves with the device");
}

/// A device's view is titled by its name with how many items it does not show and, without part
/// reads, that it reads whole files; disconnected, the status line says so and the title keeps its
/// name; Info places a file by the device's name and folder.
#[test]
fn connected_camera_view_title_status_and_info_place() {
    let mut state = SelectState {
        shown: Shown::Select,
        ..SelectState::default()
    };
    let mut device = connected(
        "X100VI",
        ConnectedKind::Camera,
        ConnectedState::Ready,
        Some(4),
    );
    device.hidden = Some(luxforge_core::catalog_types::HiddenItems { count: 1240 });
    device.part_reads = Some(false);
    let id = device.device.id;
    state.take_devices(device_list(vec![device]));
    let query = ViewQuery::of(ViewSource::Device { device_id: id });
    state.query = Some(query.clone());
    state.summary = Some(ViewSummary {
        query,
        ..summary(4, GroupLayout::default())
    });
    let shown = title(&state);
    assert_eq!(shown.name, "X100VI");
    assert!(
        shown.summary.ends_with(
            "reading whole files \u{b7} 1,240 other items not shown (video and formats \
             Luxforge does not read)"
        ),
        "{}",
        shown.summary
    );
    let selection = SelectionModel::default();
    assert!(!status_line(&state, &selection).contains("disconnected"));
    state.take_devices(device_list(Vec::new()));
    assert!(
        status_line(&state, &selection).starts_with("X100VI disconnected \u{b7} "),
        "{}",
        status_line(&state, &selection)
    );
    assert_eq!(title(&state).name, "X100VI");
    let place = FilePlace::Device(
        luxforge_core::catalog_types::DeviceLocator::new(id, "DCIM/100_FUJI").unwrap(),
    );
    assert_eq!(shown_place(&place, &state), "X100VI \u{203a} DCIM/100_FUJI");
}
