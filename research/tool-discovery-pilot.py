"""Compare MCP tool rankers on a synthetic pilot or a local ToolRet snapshot."""

import argparse
import json
import math
import re
from collections import Counter
from statistics import median
from time import perf_counter_ns


# Preserve server order and server-local discovery order for Pluto's alias tie-break.
CATALOG = [
    ("calendar", "list_events", "List calendar appointments over a date range."),
    ("calendar", "find_availability", "Check attendee availability and free time."),
    ("calendar", "create_event", "Schedule a meeting and invite attendees."),
    ("calendar", "cancel_event", "Cancel a calendar appointment."),
    ("chat", "search_messages", "Find messages and threads in chat channels."),
    ("chat", "post_message", "Send a message to a team channel."),
    ("files", "search_files", "Find documents by filename or text."),
    ("files", "list_files", "List the contents of a folder."),
    ("files", "read_file", "Read the contents of a file."),
    ("finance", "list_events", "List incoming payment events and refunds."),
    ("finance", "lookup", "Look up a customer invoice by number."),
    ("finance", "list_invoices", "List customer invoices and payment status."),
    ("issues", "lookup", "Fetch a ticket by its ID."),
    ("issues", "search_issues", "Find work tickets by status, title, or assignee."),
    ("issues", "create_issue", "File a bug report or create a work ticket."),
    ("notes", "lookup", "Find a saved note by title."),
    ("notes", "write_note", "Save a note or jot down text."),
    ("weather", "get_forecast", "Fetch a weather forecast and expected rainfall."),
    ("weather", "get_temperature", "Read the current temperature."),
]

# Each expected tuple lists all relevant tools. An empty tuple means abstain.
QUERIES = [
    ("exact", "search_files", None, ("files/search_files",)),
    ("exact", "cancel_event", None, ("calendar/cancel_event",)),
    ("exact", "list_events", "finance", ("finance/list_events",)),
    ("exact", "READ-FILE", None, ("files/read_file",)),
    ("qualified", "calendar/list_events", None, ("calendar/list_events",)),
    ("qualified", "notes/lookup", None, ("notes/lookup",)),
    ("duplicate", "list_events", None, ("calendar/list_events", "finance/list_events")),
    ("duplicate", "lookup", None, ("finance/lookup", "issues/lookup", "notes/lookup")),
    ("description", "find a ticket by ID", None, ("issues/lookup",)),
    ("description", "jot down text", None, ("notes/write_note",)),
    ("description", "show expected rainfall", None, ("weather/get_forecast",)),
    ("description", "fetch an invoice by number", None, ("finance/lookup",)),
    ("description", "list the contents of a folder", None, ("files/list_files",)),
    ("description", "messages and threads", None, ("chat/search_messages",)),
    ("description", "find open tickets by assignee", None, ("issues/search_issues",)),
    ("description", "file a bug report", None, ("issues/create_issue",)),
    ("paraphrase", "who is free tomorrow", None, ("calendar/find_availability",)),
    ("paraphrase", "when can everyone get together", None, ("calendar/find_availability",)),
    ("paraphrase", "will I need an umbrella", None, ("weather/get_forecast",)),
    ("typo", "search_mesages", None, ("chat/search_messages",)),
    ("typo", "get_temprature", None, ("weather/get_temperature",)),
    ("none", "list train departures and delays", None, ()),
    ("none", "download a podcast", None, ()),
    ("none", "weather forecast", "notes", ()),
    ("none", "which of the trains is late", None, ()),
]

COMMON = set("a an and are by can for i is it me of the to what when which who with".split())


def words(text):
    return re.findall(r"[^\W_]+", text.lower())


def meaningful(text):
    return set(words(text)) - COMMON


class Rankers:
    def __init__(self, catalog, keys=None):
        self.catalog = catalog
        self.keys = keys if keys is not None else [
            f"{server}/{name}" for server, name, _ in catalog
        ]
        self.name_words = [tuple(words(name)) for _, name, _ in catalog]
        self.name_terms = [set(tokens) - COMMON for tokens in self.name_words]
        self.description_terms = [
            meaningful(description) - names
            for (_, _, description), names in zip(catalog, self.name_terms)
        ]
        self.targets = [set(words(f"{server} / {name}")) for server, name, _ in catalog]
        self.baseline_descriptions = [
            set(words(description)) - target
            for (_, _, description), target in zip(catalog, self.targets)
        ]
        self.aliases = [f"mcp_{index}_" for index in range(len(catalog))]

        self.documents = [
            Counter(word for word in words(f"{name} {description}") if word not in COMMON)
            for _, name, description in catalog
        ]
        document_frequencies = Counter(word for doc in self.documents for word in doc)
        lengths = [doc.total() for doc in self.documents]
        mean_length = sum(lengths) / len(lengths) or 1
        self.normalizations = [1.2 * (0.25 + 0.75 * length / mean_length) for length in lengths]
        self.inverse_frequencies = {
            word: math.log1p((len(catalog) - frequency + 0.5) / (frequency + 0.5))
            for word, frequency in document_frequencies.items()
        }

    def baseline(self, query, server):
        terms = set(words(query))
        scores = []
        for index, (source, _, _) in enumerate(self.catalog):
            if server and server != source:
                continue
            score = 3 * len(terms & self.targets[index])
            score += len(terms & self.baseline_descriptions[index])
            if score:
                scores.append((-score, self.aliases[index], self.keys[index]))
        return [key for _, _, key in sorted(scores)]

    def ranked(self, query, server, use_bm25):
        prefix, slash, name = query.partition("/")
        name_tokens = tuple(words(name if slash else query))
        eligible = [
            index for index, (source, _, _) in enumerate(self.catalog)
            if not server or source == server
        ]
        exact = [
            self.keys[index] for index in eligible
            if self.name_words[index] == name_tokens
            and (not slash or self.catalog[index][0] == prefix.strip().lower())
        ]
        if exact or slash:
            return exact

        terms = meaningful(query)
        scores = []
        for index in eligible:
            score = 3 * len(terms & self.name_terms[index])
            if use_bm25:
                counts = self.documents[index]
                normalization = self.normalizations[index]
                description_score = 0.0
                for word in sorted(terms & counts.keys()):
                    frequency = counts[word]
                    description_score += self.inverse_frequencies[word] * (frequency * 2.2) / (
                        frequency + normalization
                    )
                score += description_score
            else:
                score += len(terms & self.description_terms[index])
            if score:
                source, tool_name, _ = self.catalog[index]
                scores.append((-score, f"{source}/{tool_name}", self.keys[index]))
        return [key for _, _, key in sorted(scores)]

    def methods(self):
        return {
            "pluto_baseline": self.baseline,
            "weighted_words": lambda query, server: self.ranked(query, server, False),
            "bm25_plus_name_boost": lambda query, server: self.ranked(query, server, True),
        }


def evaluate(rank):
    totals = Counter()
    misses = []
    for label, query, server, expected in QUERIES:
        results = rank(query, server)
        if len(expected) == 1:
            totals["single_total"] += 1
            totals["single_top1"] += results[:1] == list(expected)
            totals["single_top3"] += expected[0] in results[:3]
            if expected[0] not in results[:3]:
                misses.append({"query": query, "kind": label, "candidates": results[:3]})
        elif expected:
            totals["duplicate_total"] += 1
            totals["duplicate_all_in_top3"] += set(expected).issubset(results[:3])
        else:
            totals["none_total"] += 1
            totals["none_returned_candidates"] += bool(results)
    return {**totals, "single_top3_misses": misses}


def synthetic_pilot():
    rankers = Rankers(CATALOG)
    return {
        "tools": len(CATALOG),
        "queries": len(QUERIES),
        **{name: evaluate(rank) for name, rank in rankers.methods().items()},
    }


def evaluate_toolret(rank, queries):
    totals = Counter()
    timings = []
    recalls = []
    for query, expected in queries:
        for _ in range(3):
            started = perf_counter_ns()
            ranked = rank(query, None)[:3]
            timings.append((perf_counter_ns() - started) / 1_000_000)
        found = len(expected.intersection(ranked))
        recalls.append(found / len(expected))
        first_relevant = bool(expected.intersection(ranked[:1]))
        totals["first_relevant"] += first_relevant
        totals["single_target_first"] += len(expected) == 1 and first_relevant
        totals["complete_when_at_most_three_needed"] += len(expected) <= 3 and found == len(expected)
        totals["no_candidates"] += not ranked
    return {
        **totals,
        "mean_recall_at_three": round(sum(recalls) / len(queries), 4),
        "warm_query_p50_ms": round(median(timings), 3),
        "warm_query_p95_ms": round(sorted(timings)[math.ceil(0.95 * len(timings)) - 1], 3),
    }


def toolret(queries_path, tools_path):
    import duckdb

    query_rows = duckdb.read_parquet(queries_path).select("query, labels").fetchall()
    queries = [
        (query, {label["id"] for label in json.loads(labels) if label["relevance"] > 0})
        for query, labels in query_rows
    ]
    expected_keys = set().union(*(expected for _, expected in queries))
    if any(not expected for _, expected in queries):
        raise ValueError("Each ToolRet query must have at least one relevant tool")
    keys = []
    catalog = []
    # Preserve corpus row order as the proxy for Pluto's alias assignment order.
    for key, documentation in duckdb.read_parquet(tools_path).fetchall():
        source = key.rsplit("_tool_", 1)[0]
        doc = json.loads(documentation)
        description = doc.get("description")
        keys.append(key)
        catalog.append((source, doc["name"], description if isinstance(description, str) else ""))

    reports = {}
    for label, local_only in [("taskbench_daily", True), ("full_web_corpus", False)]:
        rows = [
            (key, tool) for key, tool in zip(keys, catalog)
            if not local_only or tool[0] == "taskbench_daily"
        ]
        selected_keys, selected_tools = zip(*rows)
        if not expected_keys.issubset(selected_keys):
            raise ValueError(f"{label} is missing tools required by the queries")
        rankers = Rankers(selected_tools, selected_keys)
        reports[label] = {
            "tools": len(selected_tools),
            **{name: evaluate_toolret(rank, queries) for name, rank in rankers.methods().items()},
        }
    return {
        "queries": len(queries),
        "single_target_queries": sum(len(expected) == 1 for _, expected in queries),
        "queries_with_at_most_three_targets": sum(len(expected) <= 3 for _, expected in queries),
        "catalogs": reports,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--toolret", nargs=2, metavar=("QUERIES_PARQUET", "TOOLS_PARQUET"))
    args = parser.parse_args()
    print(json.dumps(toolret(*args.toolret) if args.toolret else synthetic_pilot(), indent=2))
