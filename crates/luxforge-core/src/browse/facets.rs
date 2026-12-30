//! Facet counts (`browse.facets`), the metadata browser's columns: for each facet, every value with
//! how many items have it, most frequent first.
//!
//! Every condition of a filter is a predicate of one item (Moments without a pick included, since
//! it is decided over the whole source first), so the view a facet value predicts — the query with
//! that facet's own condition replaced by that one value — holds exactly the items that fail no
//! other condition and have that value. One pass over the source counts every facet asked.

use super::{
    Context,
    candidates::{Extra, Names, Needs, Reader, Rows},
    current_stamp,
    filter::{self, Filter},
    view::prepare,
};
use crate::{
    Error,
    catalog_types::{
        BodyIndex, Facet, FacetValue, Facets, LocalDay, SortKey, Thresholds, ViewFilter, ViewQuery,
        ViewSource,
    },
};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
};

/// One catalog-wide result. Sort, grouping, selection and client identity do not
/// enter facet counts. A repeated request can otherwise reread every row of a
/// source too large for the compact table, even when the view itself is fresh.
#[derive(Default)]
pub(crate) struct FacetCache(Option<Saved>);

struct Saved {
    key: Key,
    filter: [u8; 32],
    answer: Facets,
    /// The counts for these columns fit even with no filter on this source.
    all_fit: bool,
    /// Only a real request can arm one refresh alongside a later view.
    requested: bool,
}

#[derive(PartialEq, Eq)]
struct Key {
    written: (u64, i64),
    stamp: crate::catalog_types::ViewStamp,
    source_and_limit: [u8; 32],
}

fn digest(value: &impl serde::Serialize) -> Result<[u8; 32], Error> {
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, value)
        .map_err(|error| Error::internal(error.to_string()))?;
    Ok(digest.finalize().into())
}

impl Key {
    fn of(cx: &Context<'_>, source: &ViewSource) -> Result<Option<Self>, Error> {
        // Exclude files, collections and time-dependent sources, as for views.
        let Some(written) = super::PhotoView::version(cx.service, source)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            written,
            stamp: current_stamp(cx.service)?,
            source_and_limit: digest(&(source, cx.limit))?,
        }))
    }
}

/// Capacities of the value vectors and all their strings, in addition to the
/// fixed key and the map of at most six columns.
/// Enough for the dates and metadata of the million-photograph workload.
const MAX_FACET_BYTES: usize = 256 * 1024;

fn bytes(answer: &Facets) -> usize {
    answer
        .counts
        .values()
        .map(|column| {
            column.capacity() * size_of::<FacetValue>()
                + column
                    .iter()
                    .map(|row| {
                        row.value.as_ref().map_or(0, String::capacity)
                            + row.label.as_ref().map_or(0, String::capacity)
                    })
                    .sum::<usize>()
        })
        .sum()
}

impl FacetCache {
    pub(crate) fn read(
        &mut self,
        cx: Context<'_>,
        source: &ViewSource,
        filter: &ViewFilter,
        asked: &[Facet],
    ) -> Result<Cow<'_, Facets>, Error> {
        let Some(key) = Key::of(&cx, source)? else {
            return facets(cx, source, filter, asked).map(Cow::Owned);
        };
        let narrowed = digest(filter)?;
        if self.0.as_ref().is_none_or(|saved| {
            let columns = &saved.answer.counts;
            saved.key != key
                || saved.filter != narrowed
                || !asked.iter().all(|k| columns.contains_key(k))
                || !columns.keys().all(|k| asked.contains(k))
        }) {
            self.0 = None;
            let answer = facets(cx, source, filter, asked)?;
            if bytes(&answer) > MAX_FACET_BYTES {
                return Ok(Cow::Owned(answer));
            }
            self.0 = Some(Saved {
                key,
                filter: narrowed,
                answer,
                all_fit: *filter == ViewFilter::default(),
                requested: true,
            });
        }
        let saved = self.0.as_mut().expect("stored above");
        saved.requested = true;
        Ok(Cow::Borrowed(&saved.answer))
    }

    /// A large photo view has already read the entire source, before narrowing
    /// it. Recount the last requested columns while those rows are still here.
    /// The unfiltered answer bounds the distinct values of every subset. Check
    /// the write counters again after reading, and check the actual storage too.
    pub(super) fn refresh(
        &mut self,
        cx: &Context<'_>,
        query: &ViewQuery,
        rows: &Rows,
        filter: &Filter,
    ) {
        let Some(saved) = &mut self.0 else { return };
        if !saved.requested || !saved.all_fit || saved.answer.counts.is_empty() {
            return;
        }
        let Ok(narrowed) = digest(&query.filter) else {
            return;
        };
        if narrowed == saved.filter
            || !matches!(Key::of(cx, &query.source), Ok(Some(key)) if key == saved.key)
        {
            return;
        }
        saved.requested = false;
        let columns = saved.answer.counts.keys().copied().collect();
        let answer = count_columns(rows, filter, columns);
        if bytes(&answer) <= MAX_FACET_BYTES {
            saved.filter = narrowed;
            saved.answer = answer;
        }
    }
}

/// The condition a facet replaces.
fn condition(facet: Facet) -> u16 {
    match facet {
        Facet::Date => filter::DATES,
        Facet::Place => filter::PLACES,
        Facet::Camera => filter::CAMERAS,
        Facet::Lens => filter::LENSES,
        Facet::Kind => filter::KINDS,
        Facet::Pick => filter::PICKED,
    }
}

/// Except for dates the keys already index tables of distinct values. Count straight
/// into those slots, with slot zero for the absent value, and omit empty slots at the end.
enum Counts {
    Dates(HashMap<Option<i64>, u32>),
    Indexed(Vec<u32>),
}

impl Counts {
    fn new(facet: Facet, names: &Names) -> Self {
        let size = match facet {
            Facet::Date => return Self::Dates(HashMap::new()),
            Facet::Camera => names.bodies,
            Facet::Lens => names.lenses.len(),
            Facet::Place => names.places.len(),
            Facet::Kind => crate::SourceTag::EVERY.len(),
            Facet::Pick => 2,
        };
        Self::Indexed(vec![0; size + 1])
    }

    fn add(&mut self, key: Option<i64>) {
        match self {
            Self::Dates(days) => *days.entry(key).or_default() += 1,
            Self::Indexed(totals) => totals[key.map_or(0, |i| i as usize + 1)] += 1,
        }
    }

    fn values(self) -> Vec<(Option<i64>, u32)> {
        match self {
            Self::Dates(days) => days.into_iter().collect(),
            Self::Indexed(totals) => totals
                .into_iter()
                .enumerate()
                .filter(|(_, count)| *count != 0)
                .map(|(i, count)| ((i != 0).then_some(i as i64 - 1), count))
                .collect(),
        }
    }
}

/// Count `asked` over `source` narrowed by `filter`, under the default thresholds. Refused with
/// `validation` for a filter its source's items cannot have and for the pick facet over
/// photographs, and with `resource-limit` for a source past the context's limit. The value absent
/// counts the items that record none (undated, no place, no lens, no camera).
pub(crate) fn facets(
    cx: Context<'_>,
    source: &ViewSource,
    filter: &ViewFilter,
    asked: &[Facet],
) -> Result<Facets, Error> {
    let query = ViewQuery {
        filter: filter.clone(),
        ..ViewQuery::of(source.clone())
    };
    query.validate()?;
    if !source.over_files() && asked.contains(&Facet::Pick) {
        return Err(Error::validation("the pick facet counts files, not photos"));
    }
    let stamp = current_stamp(cx.service)?;
    let thresholds = Thresholds::default();
    let candidates = prepare(
        &mut Reader {
            service: cx.service,
            events: cx.events,
            index_revision: stamp.index_revision,
            thresholds: &thresholds,
            limit: cx.limit,
        },
        source,
        filter,
        Needs::of(filter, SortKey::CaptureTime),
        cx.probe,
    )?;
    let compiled = Filter::new(filter, candidates.names());
    let mut asked: Vec<Facet> = asked.to_vec();
    asked.sort_unstable();
    asked.dedup();
    Ok(count_columns(&candidates, &compiled, asked))
}

fn count_columns(candidates: &Rows, compiled: &Filter, asked: Vec<Facet>) -> Facets {
    let names = candidates.names();
    let mut counts: Vec<_> = asked
        .iter()
        .map(|&facet| Counts::new(facet, names))
        .collect();
    let mut count = |name: &str, body: BodyIndex, day: Option<LocalDay>, extra: &Extra| {
        let failing = compiled.conditions(name, body, day, extra);
        for (facet, counts) in asked.iter().zip(&mut counts) {
            if failing & !condition(*facet) != 0 {
                continue;
            }
            counts.add(match facet {
                Facet::Date => day.map(|day| i64::from(day.0)),
                Facet::Place => extra.place.map(i64::from),
                Facet::Camera => names.tables.camera(body).map(|_| i64::from(body.0)),
                Facet::Lens => extra.lens.map(i64::from),
                Facet::Kind => Some(extra.kind as i64),
                Facet::Pick => Some(i64::from(extra.picked)),
            });
        }
    };
    match candidates {
        Rows::Photos(table) => {
            for photo in table.photos() {
                count(photo.name, photo.body(), photo.day(), &photo.extra());
            }
        }
        Rows::Expanded(candidates) => {
            for fact in &candidates.facts {
                count(
                    &fact.name,
                    fact.body,
                    fact.local_day,
                    candidates.extra(fact.item),
                );
            }
        }
    }
    let mut answer = BTreeMap::new();
    for (facet, counts) in asked.into_iter().zip(counts) {
        let value = |key: Option<i64>| -> (Option<String>, Option<String>) {
            let Some(key) = key else {
                let label = (facet == Facet::Camera).then(|| "Unknown camera".to_owned());
                return (None, label);
            };
            match facet {
                Facet::Date => (Some(LocalDay(key as i32).to_string()), None),
                Facet::Place => (Some(names.places[key as usize].clone()), None),
                Facet::Camera => {
                    let body = crate::catalog_types::BodyIndex(key as u32);
                    (
                        Some(names.tables.body_key(body).0),
                        Some(names.tables.body_label(body)),
                    )
                }
                Facet::Lens => (Some(names.lenses[key as usize].clone()), None),
                Facet::Kind => {
                    let kind = crate::SourceTag::EVERY[key as usize];
                    (
                        Some(kind.as_str().to_owned()),
                        Some(kind.label().to_owned()),
                    )
                }
                Facet::Pick if key == 1 => (Some("picked".into()), Some("Picked".into())),
                Facet::Pick => (Some("not-picked".into()), Some("Not picked".into())),
            }
        };
        let mut listed: Vec<FacetValue> = counts
            .values()
            .into_iter()
            .map(|(key, count)| {
                let (value, label) = value(key);
                FacetValue {
                    value,
                    label,
                    count,
                }
            })
            .collect();
        // Most frequent first; then by value, the value absent last.
        listed.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| a.value.is_none().cmp(&b.value.is_none()))
                .then_with(|| a.value.cmp(&b.value))
        });
        answer.insert(facet, listed);
    }
    Facets { counts: answer }
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    use crate::{
        EditorService,
        browse::{EventCache, Probe, testing},
        catalog_types::MAX_VIEW_ITEMS,
    };
    use luxforge_test_macros::slow;

    #[test]
    #[slow]
    fn repeated_facets_follow_source_filter_columns_and_catalog_writes() {
        let fixture = testing::fixture("repeated-facets");
        let service = EditorService::open(&fixture.catalog).unwrap();
        let mut cache = FacetCache::default();
        let mut events = EventCache::default();
        let mut read = |cache: &mut FacetCache, source, filter, facet| {
            let cx = Context {
                service: &service,
                events: &mut events,
                probe: Probe::Previews,
                limit: MAX_VIEW_ITEMS,
            };
            cache
                .read(cx, &source, &filter, &[facet])
                .map(Cow::into_owned)
        };
        let all = ViewSource::AllPhotographs;
        let kind = Facet::Kind;
        let first = read(&mut cache, all.clone(), ViewFilter::default(), kind).unwrap();
        assert_eq!(
            read(&mut cache, all.clone(), ViewFilter::default(), kind).unwrap(),
            first
        );
        let unmatched = ViewFilter {
            text: Some("no-such-photo".into()),
            ..ViewFilter::default()
        };
        assert!(
            read(&mut cache, all.clone(), unmatched, kind)
                .unwrap()
                .counts[&kind]
                .is_empty()
        );
        let dates = read(&mut cache, all.clone(), ViewFilter::default(), Facet::Date).unwrap();
        assert!(dates.counts.contains_key(&Facet::Date));
        assert!(read(&mut cache, all.clone(), ViewFilter::default(), Facet::Pick).is_err());
        assert_eq!(
            read(&mut cache, all, ViewFilter::default(), kind).unwrap(),
            first
        );
        let missing = ViewSource::MissingOriginals;
        let before = read(&mut cache, missing.clone(), ViewFilter::default(), kind).unwrap();
        assert_ne!(before, first);

        // No library change, yet the same request has a different answer.
        service
            .connection
            .execute("UPDATE assets SET availability = 'missing'", [])
            .unwrap();
        assert_eq!(
            read(&mut cache, missing.clone(), ViewFilter::default(), kind).unwrap(),
            first
        );
        testing::set_index_revision(service.index().unwrap().connection(), 37);
        assert_eq!(
            read(&mut cache, missing, ViewFilter::default(), kind).unwrap(),
            first
        );
        assert_eq!(cache.0.as_ref().unwrap().key.stamp.index_revision, 37);
    }

    #[test]
    #[slow]
    fn one_read_can_refresh_one_changed_filter_from_a_views_rows() {
        let fixture = testing::fixture("shared-facet-scan");
        let service = EditorService::open(&fixture.catalog).unwrap();
        let mut cache = FacetCache::default();
        let source = ViewSource::AllPhotographs;
        let columns = [
            Facet::Date,
            Facet::Place,
            Facet::Kind,
            Facet::Lens,
            Facet::Camera,
        ];
        let read = |cache: &mut FacetCache, filter: &ViewFilter| {
            let cx = Context {
                service: &service,
                events: &mut EventCache::default(),
                probe: Probe::Previews,
                limit: MAX_VIEW_ITEMS,
            };
            cache
                .read(cx, &source, filter, &columns)
                .unwrap()
                .into_owned()
        };
        let refresh = |cache: &mut FacetCache, query: &ViewQuery| {
            let cx = Context {
                service: &service,
                events: &mut EventCache::default(),
                probe: Probe::Previews,
                limit: MAX_VIEW_ITEMS,
            };
            let rows = prepare(
                &mut Reader {
                    service: &service,
                    events: cx.events,
                    index_revision: current_stamp(&service).unwrap().index_revision,
                    thresholds: &query.thresholds,
                    limit: cx.limit,
                },
                &query.source,
                &query.filter,
                Needs::of(&query.filter, query.sort.key),
                cx.probe,
            )
            .unwrap();
            cache.refresh(&cx, query, &rows, &Filter::new(&query.filter, rows.names()));
        };
        let all = ViewQuery::of(source.clone());
        let mut search = all.clone();
        search.filter.text = Some("JPG".into());
        let full = read(&mut cache, &all.filter);
        let expected = read(&mut FacetCache::default(), &search.filter);
        assert_ne!(full, expected);
        refresh(&mut cache, &search);
        assert_eq!(cache.0.as_ref().unwrap().answer, expected);
        refresh(&mut cache, &all);
        assert_eq!(cache.0.as_ref().unwrap().answer, expected, "no new request");
        assert_eq!(read(&mut cache, &search.filter), expected);
        refresh(&mut cache, &all);
        assert_eq!(cache.0.as_ref().unwrap().answer, full);
        read(&mut cache, &all.filter);
        service
            .connection
            .execute("UPDATE assets SET availability = 'missing'", [])
            .unwrap();
        refresh(&mut cache, &search);
        assert_eq!(
            cache.0.as_ref().unwrap().answer,
            full,
            "a write invalidates the bound"
        );
        // A first read with a narrow filter gives no bound on the rest.
        assert_eq!(read(&mut cache, &search.filter), expected);
        refresh(&mut cache, &all);
        assert_eq!(cache.0.as_ref().unwrap().answer, expected);
    }

    #[test]
    fn facet_storage_counts_spare_value_and_label_capacity() {
        let mut values = Vec::with_capacity(8);
        values.push(FacetValue {
            value: Some(String::with_capacity(23)),
            label: Some(String::with_capacity(MAX_FACET_BYTES)),
            count: 1,
        });
        let answer = Facets {
            counts: BTreeMap::from([(Facet::Camera, values)]),
        };
        assert!(bytes(&answer) >= 8 * size_of::<FacetValue>() + 23 + MAX_FACET_BYTES);
    }
}
