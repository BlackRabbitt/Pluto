use std::collections::{BTreeSet, HashMap};

pub(super) struct SearchDocument {
    target_words: BTreeSet<String>,
    counts: HashMap<String, usize>,
    length: usize,
}

impl SearchDocument {
    pub(super) fn new(target: &str, name: &str, description: &str) -> Self {
        let target_words = ranking_words(&target.to_lowercase())
            .map(str::to_owned)
            .collect();
        let mut counts = HashMap::new();
        let mut length = 0;
        for word in ranking_words(&format!("{name} {description}").to_lowercase()) {
            *counts.entry(word.to_owned()).or_insert(0) += 1;
            length += 1;
        }
        Self {
            target_words,
            counts,
            length,
        }
    }
}

#[derive(Default)]
pub(super) struct SearchStatistics {
    inverse_frequencies: HashMap<String, f64>,
    mean_length: f64,
}

impl SearchStatistics {
    pub(super) fn from_documents<'a>(
        documents: impl ExactSizeIterator<Item = &'a SearchDocument>,
    ) -> Self {
        let size = documents.len() as f64;
        let mut frequencies = HashMap::<String, usize>::new();
        let mut total_length = 0;
        for document in documents {
            total_length += document.length;
            for word in document.counts.keys() {
                *frequencies.entry(word.clone()).or_insert(0) += 1;
            }
        }
        let inverse_frequencies = frequencies
            .into_iter()
            .map(|(word, frequency)| {
                let frequency = frequency as f64;
                (word, ((size - frequency + 0.5) / (frequency + 0.5)).ln_1p())
            })
            .collect();
        Self {
            inverse_frequencies,
            mean_length: if total_length == 0 {
                1.0
            } else {
                total_length as f64 / size
            },
        }
    }

    pub(super) fn score(&self, document: &SearchDocument, terms: &BTreeSet<&str>) -> f64 {
        const K1: f64 = 1.2;
        const B: f64 = 0.75;
        const NAME_MATCH_BOOST: f64 = 3.0;
        let normalization = K1 * (1.0 - B + B * document.length as f64 / self.mean_length);
        let mut score = 0.0;
        for &word in terms {
            if document.target_words.contains(word) {
                score += NAME_MATCH_BOOST;
            }
            if let Some(&count) = document.counts.get(word) {
                let frequency = count as f64;
                score += self.inverse_frequencies[word] * (frequency * (K1 + 1.0))
                    / (frequency + normalization);
            }
        }
        score
    }
}

pub(super) fn search_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

pub(super) fn ranking_words(text: &str) -> impl Iterator<Item = &str> {
    const COMMON: &[&str] = &[
        "a", "an", "and", "are", "by", "can", "for", "i", "is", "it", "me", "of", "the", "to",
        "what", "when", "which", "who", "with",
    ];
    search_words(text).filter(|word| !COMMON.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bm25_rewards_rare_terms_and_normalizes_document_length() {
        let documents = [
            SearchDocument::new("finance / lookup", "lookup", "Fetch an invoice by number."),
            SearchDocument::new("finance / summary", "summary", "Show payment status."),
            SearchDocument::new(
                "finance / activity",
                "activity",
                "Show payment status, incoming transfers, and updates to account balances.",
            ),
        ];
        let stats = SearchStatistics::from_documents(documents.iter());
        let terms = ranking_words("invoice payment").collect();

        assert!(stats.score(&documents[0], &terms) > stats.score(&documents[1], &terms));
        assert!(stats.score(&documents[1], &terms) > stats.score(&documents[2], &terms));
    }

    #[test]
    fn bm25_prefers_cancel_for_captured_calendar_lookup() {
        let list = SearchDocument::new(
            "calendar / list_events",
            "list_events",
            "List calendar appointments over a date range.",
        );
        let cancel = SearchDocument::new(
            "calendar / cancel_event",
            "cancel_event",
            "Cancel a calendar appointment.",
        );
        let stats = SearchStatistics::from_documents([&list, &cancel].into_iter());
        let terms = ranking_words("remove tomorrow's design review from my calendar").collect();

        assert!(stats.score(&cancel, &terms) > stats.score(&list, &terms));
    }
}
