//! Paridad del matcher contra `tests/fixtures/matcher/golden_cases.json`.
//!
//! Tolerancia de componentes: `±0.0001` (los valores del fixture están
//! redondeados a 6 decimales). Confianzas exactas a 4 decimales.

use serde::Deserialize;
use serde_json::Value;
use soniq_core::{
    auto_write_pick, best_match_is_recommended, merge_missing_fields, normalize_artist,
    provider_limits, score_and_sort, score_components, FileInfo, MatchCandidate, Provider,
};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/matcher/golden_cases.json"
);

#[derive(Debug, Deserialize)]
struct Golden {
    cases: Vec<Case>,
    artist_normalization_cases: Vec<NormalizationCase>,
    merge_cases: Vec<MergeCase>,
    provider_policy: ProviderPolicy,
}

#[derive(Debug, Deserialize)]
struct Case {
    id: String,
    file: FileInfo,
    candidates: Vec<MatchCandidate>,
    expected: Expected,
}

#[derive(Debug, Deserialize)]
struct Expected {
    components: Vec<Components>,
    confidences: Vec<f64>,
    order: Vec<OrderItem>,
    recommended: bool,
    auto_write_eligible: bool,
    auto_write_pick: Option<OrderItem>,
}

#[derive(Debug, Deserialize)]
struct Components {
    title: f64,
    artist: f64,
    duration: f64,
    album: f64,
}

#[derive(Debug, Deserialize, PartialEq)]
struct OrderItem {
    source: String,
    title: String,
    confidence: f64,
}

#[derive(Debug, Deserialize)]
struct NormalizationCase {
    input: String,
    expected: String,
}

#[derive(Debug, Deserialize)]
struct MergeCase {
    id: String,
    chosen: MatchCandidate,
    others: Vec<MatchCandidate>,
    expected: Value,
}

#[derive(Debug, Deserialize)]
struct ProviderPolicy {
    query_limits: serde_json::Map<String, Value>,
}

fn load() -> Golden {
    let raw = std::fs::read_to_string(FIXTURE).expect("leer golden_cases.json");
    serde_json::from_str(&raw).expect("parsear golden_cases.json")
}

fn assert_close(actual: f64, expected: f64, context: &str) {
    assert!(
        (actual - expected).abs() <= 1e-4,
        "{context}: {actual} != {expected}"
    );
}

#[test]
fn golden_cases_score_order_recommend_and_auto_write() {
    let golden = load();
    assert!(!golden.cases.is_empty());

    for case in golden.cases {
        let mut candidates = case.candidates.clone();

        for (index, components) in case.expected.components.iter().enumerate() {
            let actual = score_components(&case.file, &candidates[index]);
            assert_close(actual.title, components.title, &format!("{} components[{index}].title", case.id));
            assert_close(
                actual.artist,
                components.artist,
                &format!("{} components[{index}].artist", case.id),
            );
            assert_close(
                actual.duration,
                components.duration,
                &format!("{} components[{index}].duration", case.id),
            );
            assert_close(
                actual.album,
                components.album,
                &format!("{} components[{index}].album", case.id),
            );
        }

        score_and_sort(&case.file, &mut candidates);

        for (index, expected) in case.expected.confidences.iter().enumerate() {
            // Las confianzas del fixture están en el orden de entrada; para
            // compararlas hay que recuperar ese orden por `source_id`.
            let original = &case.candidates[index];
            let scored = candidates
                .iter()
                .find(|candidate| candidate.source_id == original.source_id)
                .expect("candidato puntuado");
            assert!(
                (scored.confidence_or_zero() - expected).abs() <= 1e-9,
                "{} confidences[{index}]: {:?} != {expected}",
                case.id,
                scored.confidence
            );
        }

        let actual_order: Vec<OrderItem> = candidates
            .iter()
            .map(|candidate| OrderItem {
                source: candidate.source.as_str().to_string(),
                title: candidate.title.clone(),
                confidence: candidate.confidence_or_zero(),
            })
            .collect();
        assert_eq!(actual_order, case.expected.order, "{} order", case.id);

        assert_eq!(
            best_match_is_recommended(&candidates),
            case.expected.recommended,
            "{} recommended",
            case.id
        );

        let pick = auto_write_pick(&candidates);
        assert_eq!(
            pick.is_some(),
            case.expected.auto_write_eligible,
            "{} auto_write_eligible",
            case.id
        );
        match (&case.expected.auto_write_pick, pick) {
            (Some(expected), Some(actual)) => {
                assert_eq!(actual.source.as_str(), expected.source, "{} pick source", case.id);
                assert_eq!(actual.title, expected.title, "{} pick title", case.id);
                assert!(
                    (actual.confidence_or_zero() - expected.confidence).abs() <= 1e-9,
                    "{} pick confidence",
                    case.id
                );
            }
            (None, None) => {}
            (expected, actual) => panic!(
                "{} auto_write_pick: esperado {expected:?}, obtenido {:?}",
                case.id,
                actual.map(|candidate| (candidate.source.as_str(), candidate.title.as_str()))
            ),
        }
    }
}

#[test]
fn golden_artist_normalization_cases() {
    let golden = load();
    assert_eq!(golden.artist_normalization_cases.len(), 13);
    for case in golden.artist_normalization_cases {
        assert_eq!(
            normalize_artist(&case.input),
            case.expected,
            "normalización de {:?}",
            case.input
        );
    }
}

#[test]
fn golden_merge_cases() {
    let golden = load();
    assert_eq!(golden.merge_cases.len(), 3);
    for case in golden.merge_cases {
        let merged = merge_missing_fields(&case.chosen, &case.others);
        let serialized = serde_json::to_value(&merged).expect("serializar candidato fusionado");
        let expected = case
            .expected
            .as_object()
            .expect("expected de merge debe ser objeto");
        for (field, expected_value) in expected {
            assert_eq!(
                &serialized[field], expected_value,
                "{} campo {field}",
                case.id
            );
        }
    }
}

#[test]
fn golden_provider_policy_limits() {
    let golden = load();
    for (name, value) in golden.provider_policy.query_limits {
        let expected_limit = value["query_limit"].as_u64().unwrap() as usize;
        let expected_min = value["min_results_for_fallback"].as_u64().unwrap() as usize;
        let provider = match name.as_str() {
            "default" => Provider::Other("lastfm".to_string()),
            other => Provider::from_source(other),
        };
        assert_eq!(
            provider_limits(&provider),
            (expected_limit, expected_min),
            "límites de {name}"
        );
    }
}
