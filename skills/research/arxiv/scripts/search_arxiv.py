#!/usr/bin/env python3
"""Search arXiv and display results in a clean format.

Usage:
    python search_arxiv.py "GRPO reinforcement learning"
    python search_arxiv.py "GRPO reinforcement learning" --max 10
    python search_arxiv.py "GRPO reinforcement learning" --sort date
    python search_arxiv.py --author "Yann LeCun" --max 5
    python search_arxiv.py --category cs.AI --sort date --max 10
    python search_arxiv.py --id 2402.03300
    python search_arxiv.py --id 2402.03300,2401.12345 --metadata  # compact JSON Lines
"""
import json
import re
import sys
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET

NS = {"a": "http://www.w3.org/2005/Atom"}


def _emit_metadata(entries, requested):
    found = set()
    for entry in entries:
        paper_id = entry.findtext("a:id", "", NS).strip().split("/abs/")[-1]
        title = " ".join(entry.findtext("a:title", "", NS).split())
        published = entry.findtext("a:published", "", NS)[:10]
        author = entry.findtext("a:author/a:name", "", NS).strip()
        if not all((paper_id, title, author, published)) or paper_id.startswith(
            ("http:", "https:")
        ):
            sys.exit("Incomplete or error entry in arXiv response")
        found.update((paper_id, re.sub(r"v[0-9]+$", "", paper_id)))
        row = {
            "id": paper_id,
            "title": title,
            "first_author": author,
            "published": published,
        }
        print(json.dumps(row, ensure_ascii=False, separators=(",", ":")))
    missing = [p for p in requested if p not in found]
    if missing:
        print("Missing arXiv IDs: " + ", ".join(missing), file=sys.stderr)
        sys.exit(1)


def _print_entries(root, entries):
    if not entries:
        print("No results found.")
        return

    total = root.find("{http://a9.com/-/spec/opensearch/1.1/}totalResults")
    if total is not None:
        print(f"Found {total.text} results (showing {len(entries)})\n")

    for i, entry in enumerate(entries):
        title = entry.find("a:title", NS).text.strip().replace("\n", " ")
        raw_id = entry.find("a:id", NS).text.strip()
        full_id = raw_id.split("/abs/")[-1] if "/abs/" in raw_id else raw_id
        arxiv_id = re.sub(r"v[0-9]+$", "", full_id)
        published = entry.find("a:published", NS).text[:10]
        updated = entry.find("a:updated", NS).text[:10]
        authors = ", ".join(
            a.find("a:name", NS).text for a in entry.findall("a:author", NS)
        )
        summary = entry.find("a:summary", NS).text.strip().replace("\n", " ")
        cats = ", ".join(c.get("term") for c in entry.findall("a:category", NS))

        version = full_id[len(arxiv_id) :] if full_id != arxiv_id else ""
        print(f"{i+1}. {title}")
        print(
            f"   ID: {arxiv_id}{version} | Published: {published} | Updated: {updated}"
        )
        print(f"   Authors: {authors}")
        print(f"   Categories: {cats}")
        suffix = "..." if len(summary) > 300 else ""
        print(f"   Abstract: {summary[:300]}{suffix}")
        print(
            f"   Links: https://arxiv.org/abs/{arxiv_id} | https://arxiv.org/pdf/{arxiv_id}"
        )
        print()


def _build_params(opts):
    params = {}
    ids = opts.get("ids")
    requested = [p.strip() for p in ids.split(",")] if ids else []
    max_results = opts.get("max_results")
    if max_results is None:
        max_results = len(requested) or 5

    if ids:
        params["id_list"] = urllib.parse.quote(",".join(requested), safe=",/")
    else:
        parts = []
        if opts.get("query"):
            parts.append(f'all:{urllib.parse.quote(opts["query"])}')
        if opts.get("author"):
            parts.append(f'au:{urllib.parse.quote(opts["author"])}')
        if opts.get("category"):
            parts.append(f'cat:{opts["category"]}')
        if not parts:
            print("Error: provide a query, --author, --category, or --id")
            sys.exit(1)
        params["search_query"] = "+AND+".join(parts)

    params["max_results"] = str(max_results)
    sort = opts.get("sort", "relevance")
    sort_map = {
        "relevance": "relevance",
        "date": "submittedDate",
        "updated": "lastUpdatedDate",
    }
    params["sortBy"] = sort_map.get(sort, sort)
    params["sortOrder"] = "descending"
    return params, requested


def search(opts):
    params, requested = _build_params(opts)
    query_str = "&".join(f"{k}={v}" for k, v in params.items())
    url = "https://export.arxiv.org/api/query?" + query_str

    req = urllib.request.Request(url, headers={"User-Agent": "HermesAgent/1.0"})
    with urllib.request.urlopen(req, timeout=15) as resp:
        data = resp.read()

    root = ET.fromstring(data)
    entries = root.findall("a:entry", NS)

    if opts.get("metadata"):
        _emit_metadata(entries, requested)
        return

    _print_entries(root, entries)


def _parse_args(argv):
    opts = {
        "query": None,
        "author": None,
        "category": None,
        "ids": None,
        "max_results": None,
        "metadata": False,
        "sort": "relevance",
    }
    flags = {
        "--max": ("max_results", int),
        "--sort": ("sort", str),
        "--author": ("author", str),
        "--category": ("category", str),
        "--id": ("ids", str),
    }
    i = 0
    positional = []
    while i < len(argv):
        arg = argv[i]
        if arg == "--metadata":
            opts["metadata"] = True
            i += 1
        elif arg in flags and i + 1 < len(argv):
            key, cast = flags[arg]
            opts[key] = cast(argv[i + 1])
            i += 2
        else:
            positional.append(arg)
            i += 1
    if positional:
        opts["query"] = " ".join(positional)
    return opts


if __name__ == "__main__":
    cli_args = sys.argv[1:]
    if not cli_args or cli_args[0] in ("-h", "--help"):
        print(__doc__)
        sys.exit(0)
    search(_parse_args(cli_args))
