use super::*;

fn page(title: &str, body: &str) -> WikiPageInput {
    WikiPageInput { title: title.into(), body: body.into(), ..Default::default() }
}

fn repo() -> (WikiRepo, String) {
    let repo = WikiRepo::new(crate::memory_wiki());
    let space = repo.ensure_space("global", "", "Personal").unwrap().id;
    (repo, space)
}

#[test]
fn a_new_space_starts_with_its_schema_page() {
    let (repo, space) = repo();
    let schema = repo.resolve(&space, "WIKI").unwrap().unwrap();
    assert_eq!(schema.kind, "schema");
    assert!(schema.body.contains("## Ingest"));
    // Idempotent.
    repo.ensure_space("global", "", "Personal").unwrap();
    assert_eq!(repo.index(&space).unwrap().len(), 1);
}

#[test]
fn links_resolve_when_their_page_appears_and_follow_renames() {
    let (repo, space) = repo();
    let a = repo.write_page(&space, page("DuckDB", "Embedded OLAP. See [[Hybrid Search]]."), "user", None).unwrap();
    assert_eq!(repo.lint(&space).unwrap().unresolved, vec![("Hybrid Search".to_owned(), 1)]);
    let b = repo.write_page(&space, page("Hybrid Search", "BM25 plus vectors in [[duckdb]]."), "user", None).unwrap();
    assert!(repo.lint(&space).unwrap().unresolved.is_empty());
    assert_eq!(repo.graph().backlinks(&b.id).unwrap().len(), 1);
    assert_eq!(repo.graph().backlinks(&a.id).unwrap()[0].0, b.id);

    // Renamed: the old title stays an alias, so [[Hybrid Search]] still resolves.
    repo.write_page(
        &space,
        WikiPageInput { id: b.id.clone(), ..page("Retrieval", "BM25 plus vectors in [[duckdb]].") },
        "user",
        None,
    )
    .unwrap();
    assert_eq!(repo.resolve(&space, "hybrid search").unwrap().unwrap().id, b.id);
    assert!(repo.lint(&space).unwrap().unresolved.is_empty());

    repo.delete_page(&b.id, "user", None).unwrap();
    assert_eq!(repo.lint(&space).unwrap().unresolved, vec![("Hybrid Search".to_owned(), 1)]);
}

#[test]
fn resaving_links_observes_slug_precedence_and_space_isolation() {
    let (repo, space) = repo();
    let other = repo.ensure_space("project", "other", "Other").unwrap().id;
    let foreign = repo.write_page(&other, page("Shared", "other space"), "user", None).unwrap();
    let alias = repo
        .write_page(
            &space,
            WikiPageInput { aliases: vec!["Shared".into()], ..page("Original", "alias target") },
            "user",
            None,
        )
        .unwrap();
    let source = repo.write_page(&space, page("Source", "[[Shared#Section]] and [[Missing]]"), "user", None).unwrap();
    assert_eq!(repo.graph().backlinks(&alias.id).unwrap()[0].0, source.id);
    assert!(repo.graph().backlinks(&foreign.id).unwrap().is_empty());

    let direct = repo.write_page(&space, page("Shared", "slug target"), "user", None).unwrap();
    // Existing resolved links retain their destination until their source is saved.
    assert_eq!(repo.graph().backlinks(&alias.id).unwrap()[0].0, source.id);
    repo.write_page(&space, WikiPageInput { id: source.id.clone(), ..page("Source", &source.body) }, "user", None)
        .unwrap();
    assert!(repo.graph().backlinks(&alias.id).unwrap().is_empty());
    assert_eq!(repo.graph().backlinks(&direct.id).unwrap()[0].0, source.id);
    assert_eq!(repo.lint(&space).unwrap().unresolved, vec![("Missing".into(), 1)]);
}

#[test]
fn a_stale_edit_is_refused() {
    let (repo, space) = repo();
    let p = repo.write_page(&space, page("A", "one"), "user", None).unwrap();
    repo.write_page(&space, WikiPageInput { id: p.id.clone(), base_rev: Some(1), ..page("A", "two") }, "user", None)
        .unwrap();
    let err = repo
        .write_page(&space, WikiPageInput { id: p.id.clone(), base_rev: Some(1), ..page("A", "three") }, "llm", None)
        .unwrap_err();
    assert!(err.to_string().contains("changed since revision 1"), "{err}");
}

#[test]
fn an_ingest_rolls_back_as_a_whole() {
    let (repo, space) = repo();
    let kept = repo.write_page(&space, page("Kept", "original text"), "user", None).unwrap();
    repo.write_page(
        &space,
        WikiPageInput { id: kept.id.clone(), ..page("Kept", "rewritten [[New]]") },
        "llm",
        Some("op1"),
    )
    .unwrap();
    let created = repo.write_page(&space, page("New", "made by the ingest"), "llm", Some("op1")).unwrap();
    assert_eq!(repo.rollback("op1", "user").unwrap(), 2);
    assert_eq!(repo.page(&kept.id).unwrap().unwrap().body, "original text");
    assert!(repo.page(&created.id).unwrap().is_none());
    assert!(repo.revisions(&kept.id).unwrap().iter().any(|r| r.op_id.as_deref() == Some("undo:op1")));
}

#[test]
fn an_operation_lists_the_spaces_it_wrote() {
    let (repo, global) = repo();
    let project = repo.ensure_space("project", "k1", "App").unwrap().id;
    repo.write_page(&global, page("Mine", "x"), "llm", Some("op1")).unwrap();
    repo.write_page(&project, page("Theirs", "y"), "llm", Some("op1")).unwrap();
    let gone = repo.write_page(&project, page("Gone", "z"), "llm", Some("op2")).unwrap();
    assert_eq!(repo.op_spaces("op1").unwrap(), [global.clone(), project.clone()]);
    assert_eq!(repo.op_spaces("op2").unwrap(), std::slice::from_ref(&project));
    repo.delete_page(&gone.id, "user", None).unwrap();
    assert_eq!(repo.op_spaces("op2").unwrap(), [project], "snapshots preserve a deleted page's space");
    assert!(repo.op_spaces("none").unwrap().is_empty());
}

#[test]
fn lint_finds_orphans_and_unsourced_pages() {
    let (repo, space) = repo();
    let src = repo.add_source(&space, "file", Some("/notes/a.md"), Some("A"), "raw text").unwrap();
    assert_eq!(
        repo.add_source(&space, "file", Some("/x"), None, "raw text").unwrap().id,
        src.id,
        "same text, same source"
    );
    repo.write_page(
        &space,
        WikiPageInput { sources: vec![src.id.clone()], ..page("Linked", "[[Orphan]] mention") },
        "u",
        None,
    )
    .unwrap();
    repo.write_page(&space, page("Orphan", "nobody cites this"), "u", None).unwrap();
    repo.write_page(&space, page("Alone", "no links in, no sources"), "u", None).unwrap();
    let lint = repo.lint(&space).unwrap();
    let names = |v: &[WikiPageSummary]| v.iter().map(|p| p.title.clone()).collect::<Vec<_>>();
    assert_eq!(names(&lint.orphans), ["Alone", "Linked"]);
    assert_eq!(names(&lint.unsourced), ["Alone", "Orphan"]);
}

#[test]
fn index_and_log_render_as_markdown() {
    let (repo, space) = repo();
    let p = repo
        .write_page(
            &space,
            WikiPageInput { kind: "entity".into(), ..page("DuckDB", "An embedded database. More.") },
            "u",
            None,
        )
        .unwrap();
    assert_eq!(p.summary, "An embedded database.");
    let index = repo.index_markdown(&space).unwrap();
    assert!(index.contains("## entity\n\n- [[DuckDB]] — An embedded database."), "{index}");
    repo.log(&space, "ingest", "DuckDB docs", std::slice::from_ref(&p.id), None).unwrap();
    let log = repo.log_markdown(&space, 10).unwrap();
    assert!(log.contains("] ingest | DuckDB docs"), "{log}");
}

#[test]
fn hybrid_search_finds_by_words_meaning_and_typos() {
    let (repo, space) = repo();
    let duck = repo
        .write_page(&space, page("DuckDB", "An embedded analytical database with full text search."), "u", None)
        .unwrap();
    let cat = repo.write_page(&space, page("Cats", "Small furry animals that sleep a lot."), "u", None).unwrap();
    repo.write_page(&space, page("知识库", "混合检索结合关键词与向量。"), "u", None).unwrap();

    // Lexical (BM25 if the fts extension is shipped, ILIKE otherwise).
    let hits = repo.search(&space, "analytical database", None, 5).unwrap();
    assert_eq!(hits[0].page_id, duck.id);
    assert!(hits[0].via.bm25);
    // CJK through bigrams.
    assert_eq!(repo.search(&space, "混合检索", None, 5).unwrap()[0].title, "知识库");
    // With the fts extension shipped (THOUGHTWORKS_DUCKDB_EXT_DIR) the BM25 index is built for real.
    if repo.store().extensions().fts {
        repo.refresh_index().unwrap();
        assert_eq!(repo.search(&space, "analytical database", None, 5).unwrap()[0].page_id, duck.id);
        repo.write_page(&space, page("Later", "database again"), "u", None).unwrap();
        assert!(repo.refresh_index().unwrap(), "a write marks the index stale");
    }
    // Fuzzy: a typo in the title.
    let typo = repo.search(&space, "DuckBD", None, 5).unwrap();
    assert_eq!(typo[0].page_id, duck.id);
    assert!(typo[0].via.fuzzy);

    // Semantic: vectors for every chunk, the query closest to "Cats".
    repo.configure_embedding(Some(("m1", 3))).unwrap();
    let pending = repo.chunks_without_vectors("m1", 100).unwrap();
    let vecs: Vec<(i64, Vec<f32>)> = pending
        .iter()
        .map(|(id, text)| (*id, if text.contains("furry") { vec![1.0, 0.0, 0.0] } else { vec![10.0, 100.0, 0.0] }))
        .collect();
    repo.put_vectors("m1", &vecs).unwrap();
    assert!(repo.chunks_without_vectors("m1", 100).unwrap().is_empty());
    let semantic = repo.search(&space, "pets", Some(&[0.9, 0.1, 0.0]), 5).unwrap();
    assert_eq!(semantic[0].page_id, cat.id);
    assert!(semantic[0].via.vector && !semantic[0].via.bm25);
}

#[test]
fn graph_walks_neighbourhoods_paths_and_ghosts() {
    let (repo, space) = repo();
    let a = repo.write_page(&space, page("A", "[[B]] [[Ghost]]"), "u", None).unwrap();
    let b = repo.write_page(&space, page("B", "[[C]]"), "u", None).unwrap();
    let c = repo.write_page(&space, page("C", "end"), "u", None).unwrap();
    let d = repo.write_page(&space, page("D", "[[C]]"), "u", None).unwrap();
    let g = repo.graph();

    let local = g.local(&space, &a.id, 1, true, 100, None).unwrap();
    let mut ids: Vec<_> = local.nodes.iter().map(|n| n.id.clone()).collect();
    ids.sort();
    let mut want = vec![a.id.clone(), b.id.clone(), "ghost:Ghost".to_owned()];
    want.sort();
    assert_eq!(ids, want);
    let two = g.local(&space, &a.id, 2, false, 100, None).unwrap();
    assert_eq!(two.nodes.iter().find(|n| n.id == c.id).unwrap().depth, 2);
    assert!(two.nodes.iter().all(|n| n.kind != "ghost"));

    assert_eq!(
        g.path(&space, &a.id, &d.id, 5).unwrap(),
        Some(vec![a.id.clone(), b.id.clone(), c.id.clone(), d.id.clone()])
    );
    assert_eq!(g.hubs(&space, 1).unwrap()[0].0, c.id);

    let global = g.global(&space, false, 3, None).unwrap();
    assert_eq!(global.nodes.len(), 3);
    assert_eq!(global.omitted, 2, "five pages (with WIKI) trimmed to three");
    assert!(global.edges.iter().all(|e| global.nodes.iter().any(|n| n.id == e.source)));
}

#[test]
fn graph_tag_filters_require_the_complete_intersection_before_trimming() {
    let (repo, space) = repo();
    repo.write_page(&space, WikiPageInput {
        tags: vec!["database".into()], ..page("Database only", "[[Storage only]] [[Both]]")
    }, "u", None).unwrap();
    repo.write_page(&space, WikiPageInput {
        tags: vec!["storage".into()], ..page("Storage only", "[[Database only]]")
    }, "u", None).unwrap();
    let both = repo.write_page(&space, WikiPageInput {
        tags: vec!["database".into(), "storage".into()], ..page("Both", "the intersection")
    }, "u", None).unwrap();
    let mut filters = WikiGraphFilters {
        tags: Some(vec!["database".into(), "storage".into()]), ..Default::default()
    };
    let graph = repo.graph().global(&space, false, 1, Some(&filters)).unwrap();
    assert_eq!(graph.nodes.len(), 1);
    assert_eq!(graph.nodes[0].id, both.id);
    assert_eq!(graph.omitted, 0, "single-tag matches must not consume the cap or count as omitted");
    filters.tags.as_mut().unwrap().push("absent".into());
    assert!(repo.graph().global(&space, false, 100, Some(&filters)).unwrap().nodes.is_empty());
    filters.tags = Some(Vec::new());
    assert_eq!(repo.graph().global(&space, false, 100, Some(&filters)).unwrap().nodes.len(), 4);
}

#[test]
fn graph_local_recursion_preserves_shortest_depths_through_cycles() {
    let (repo, space) = repo();
    let a = repo.write_page(&space, page("A", "[[B]] [[C]]"), "u", None).unwrap();
    let b = repo.write_page(&space, page("B", "[[C]] [[D]]"), "u", None).unwrap();
    let c = repo.write_page(&space, page("C", "[[A]] [[D]]"), "u", None).unwrap();
    let d = repo.write_page(&space, page("D", "[[B]]"), "u", None).unwrap();
    repo.write_page(&space, page("Outside", "disconnected"), "u", None).unwrap();
    let graph = repo.graph().local(&space, &a.id, 5, false, 100, None).unwrap();
    assert_eq!(graph.nodes.len(), 4);
    for (id, depth) in [(&a.id, 0), (&b.id, 1), (&c.id, 1), (&d.id, 2)] {
        assert_eq!(graph.nodes.iter().find(|node| &node.id == id).unwrap().depth, depth);
    }
    assert_eq!(graph.omitted, 0);
    let bounded = repo.graph().local(&space, &a.id, 1, false, 100, None).unwrap();
    assert_eq!(bounded.nodes.len(), 3);
    assert!(bounded.nodes.iter().all(|node| node.id != d.id));
}

#[test]
fn graph_paths_preserve_shortest_routes_and_require_a_scoped_seed() {
    let (repo, space) = repo();
    let a = repo.write_page(&space, page("A", "[[B]] [[C]]"), "u", None).unwrap();
    let b = repo.write_page(&space, page("B", "end"), "u", None).unwrap();
    let c = repo.write_page(&space, page("C", "[[D]]"), "u", None).unwrap();
    let d = repo.write_page(&space, page("D", "[[B]]"), "u", None).unwrap();
    let graph = repo.graph();
    assert_eq!(graph.path(&space, &a.id, &b.id, 5).unwrap(), Some(vec![a.id.clone(), b.id.clone()]));
    assert_eq!(graph.path(&space, &b.id, &a.id, 5).unwrap(), Some(vec![b.id.clone(), a.id.clone()]));
    assert_eq!(graph.path(&space, &a.id, &d.id, 1).unwrap(), None);
    let diamond = graph.path(&space, &a.id, &d.id, 5).unwrap().unwrap();
    assert_eq!(diamond.len(), 3);
    assert_eq!(diamond[0], a.id);
    assert_eq!(diamond[2], d.id);
    assert!(diamond[1] == b.id || diamond[1] == c.id);
    assert_eq!(graph.path(&space, &a.id, &d.id, 2).unwrap(), Some(diamond));
    assert_eq!(graph.path(&space, &a.id, &a.id, 0).unwrap(), Some(vec![a.id.clone()]));
    let missing = "00000000-0000-0000-0000-000000000000";
    assert_eq!(graph.path(&space, missing, missing, 5).unwrap(), None);
    let other = repo.ensure_space("project", "foreign-path", "Foreign").unwrap().id;
    let foreign = repo.write_page(&other, page("A", "private"), "u", None).unwrap();
    assert_eq!(graph.path(&space, &foreign.id, &foreign.id, 5).unwrap(), None);
    assert_eq!(graph.path(&space, &foreign.id, &a.id, 5).unwrap(), None);
    assert_eq!(graph.path(&space, &a.id, &foreign.id, 5).unwrap(), None);
}

#[test]
fn graph_filters_pages_before_the_cap_and_reports_only_matching_omissions() {
    let (repo, space) = repo();
    let hub = repo.write_page(&space, page("Hub", "[[Noise]] [[Another]]"), "u", None).unwrap();
    repo.write_page(&space, page("Noise", "[[Hub]]"), "u", None).unwrap();
    repo.write_page(&space, page("Another", "[[Hub]]"), "u", None).unwrap();
    let target = repo.write_page(&space, WikiPageInput {
        kind: "entity".into(), tags: vec!["database".into()], ..page("Selected", "standalone")
    }, "u", None).unwrap();
    repo.store().with(|c| {
        c.execute("UPDATE wiki_page SET slug = 'guides/storage', updated_at = '2025-03-10T12:00:00Z' WHERE id = ?", [&target.id])?;
        Ok(())
    }).unwrap();
    let mut filters = WikiGraphFilters {
        query: Some("GUIDES/".into()), kinds: Some(vec!["entity".into()]), tags: Some(vec!["database".into()]),
        updated_after: Some("2025-03-10T00:00:00Z".into()), updated_before: Some("2025-03-11T00:00:00Z".into()),
        ..Default::default()
    };
    let graph = repo.graph().global(&space, false, 1, Some(&filters)).unwrap();
    assert_eq!(graph.nodes.len(), 1);
    assert_eq!(graph.nodes[0].id, target.id);
    assert_eq!(graph.nodes[0].slug, "guides/storage");
    assert!(graph.nodes[0].created_at.ends_with('Z'));
    assert_eq!(graph.nodes[0].updated_at, "2025-03-10T12:00:00.000000Z");
    assert_eq!(graph.omitted, 0);
    filters.kinds = Some(vec!["answer".into()]);
    assert!(repo.graph().global(&space, false, 1, Some(&filters)).unwrap().nodes.is_empty());
    filters.kinds = Some(vec!["entity".into()]);
    filters.tags = Some(vec!["unrelated".into()]);
    assert!(repo.graph().global(&space, false, 1, Some(&filters)).unwrap().nodes.is_empty());
    filters.tags = Some(vec!["database".into()]);
    filters.updated_after = Some("2025-03-11T00:00:00Z".into());
    assert!(repo.graph().global(&space, false, 1, Some(&filters)).unwrap().nodes.is_empty());
    filters.updated_after = Some("2025-03-10T00:00:00Z".into());
    filters.show_orphans = Some(false);
    assert!(repo.graph().global(&space, false, 1, Some(&filters)).unwrap().nodes.is_empty());
    filters.show_orphans = Some(true);
    filters.updated_before = Some("2025-03-09T00:00:00Z".into());
    assert!(repo.graph().global(&space, false, 1, Some(&filters)).unwrap().nodes.is_empty());
    let connected = repo.graph().global(&space, false, 1, Some(&WikiGraphFilters {
        show_orphans: Some(false), ..Default::default()
    })).unwrap();
    assert_eq!(connected.nodes[0].id, hub.id);
    assert_eq!(connected.omitted, 2);
    let empty = repo.graph().global(&space, false, 0, Some(&WikiGraphFilters {
        query: Some("Selected".into()), ..Default::default()
    })).unwrap();
    assert!(empty.nodes.is_empty());
    assert_eq!(empty.omitted, 1);
}

#[test]
fn graph_synthetic_nodes_are_scoped_filtered_and_bounded_by_hops() {
    let (repo, space) = repo();
    let other = repo.ensure_space("project", "private", "Private").unwrap().id;
    let source = repo.add_source(&space, "file", Some("/guide.md"), Some("Guide"), "guide").unwrap();
    let secret = repo.add_source(&other, "file", Some("/secret.md"), Some("Secret"), "secret").unwrap();
    let root = repo.write_page(&space, WikiPageInput {
        tags: vec!["shared".into()], sources: vec![source.id.clone(), secret.id.clone()],
        ..page("Root", "[[Missing]] [[Neighbor]] ![[Neighbor]]")
    }, "u", None).unwrap();
    let neighbor = repo.write_page(&space, WikiPageInput {
        tags: vec!["shared".into()], ..page("Neighbor", "[[Root]]")
    }, "u", None).unwrap();
    let foreign = repo.write_page(&other, WikiPageInput {
        tags: vec!["private".into()], sources: vec![secret.id.clone()], ..page("Foreign", "[[Private Ghost]]")
    }, "u", None).unwrap();
    // Legacy or imported bad associations cannot leak another space's pages or sources.
    repo.store().with(|c| {
        c.execute("INSERT INTO wiki_link VALUES (?, ?, 'Foreign', NULL, 'wikilink', 1)", params![root.id, foreign.id])?;
        Ok(())
    }).unwrap();
    let filters = WikiGraphFilters { show_tags: Some(true), show_sources: Some(true), ..Default::default() };
    let graph = repo.graph().local(&space, &root.id, 1, true, 100, Some(&filters)).unwrap();
    let mut ids: Vec<_> = graph.nodes.iter().map(|n| n.id.clone()).collect();
    ids.sort();
    let mut expected = vec![root.id.clone(), neighbor.id.clone(), "ghost:Missing".into(), "tag:shared".into(), format!("source:{}", source.id)];
    expected.sort();
    assert_eq!(ids, expected);
    assert!(graph.nodes.iter().all(|n| n.depth == if n.id == root.id { 0 } else { 1 }));
    assert!(graph.edges.iter().any(|e| e.source == root.id && e.target == neighbor.id && e.kind == "embed"));
    assert!(graph.edges.iter().any(|e| e.source == root.id && e.target == neighbor.id && e.kind == "wikilink"));
    assert!(graph.edges.iter().any(|e| e.kind == "tag"));
    assert!(graph.edges.iter().any(|e| e.kind == "source"));
    let capped = repo.graph().local(&space, &root.id, 1, true, 2, Some(&filters)).unwrap();
    assert_eq!(capped.nodes[0].id, root.id);
    assert_eq!(capped.omitted, 3);
    assert!(capped.edges.iter().all(|e| capped.nodes.iter().any(|n| n.id == e.source)
        && capped.nodes.iter().any(|n| n.id == e.target)));
    let zero = repo.graph().local(&space, &root.id, 0, true, 100, Some(&filters)).unwrap();
    assert_eq!(zero.nodes.len(), 1);
    assert!(zero.edges.is_empty());
    let filtered = repo.graph().global(&space, true, 100, Some(&WikiGraphFilters {
        query: Some("Neighbor".into()), ..filters
    })).unwrap();
    assert_eq!(filtered.nodes.len(), 2, "only Neighbor and its own tag remain");
    assert!(filtered.nodes.iter().all(|n| n.id == neighbor.id || n.id == "tag:shared"));
    assert!(repo.graph().local(&space, &foreign.id, 2, true, 100, None).unwrap().nodes.is_empty());
}

#[test]
fn connections_include_context_alias_targets_ghosts_and_only_unlinked_prose() {
    let (repo, space) = repo();
    let target = repo.write_page(&space, WikiPageInput {
        aliases: vec!["Engine".into()], ..page("Duck Database", "[[Missing#Draft]]")
    }, "u", None).unwrap();
    let body = "See [[Engine#Details|Duck Database]] and ![[duck-database]].\n\
                Engine in prose; Duck Database too.\n\
                duck-database is the slug.\n\
                `Engine` and ``Duck Database ` Engine``\n\
                ```text\nEngine\n```\n\
                [Engine](https://example.com/Engine)\n\
                [Duck Database][ref]\n\
                Engineering and superduck-databaseword\n\
                ~~~\nDuck Database\n~~~\n\
                [[Engine]] then Engine in prose.";
    let src = repo.write_page(&space, page("Reader", body), "u", None).unwrap();
    let other = repo.ensure_space("project", "elsewhere", "Elsewhere").unwrap().id;
    let foreign = repo.write_page(&other, page("Private reader", "Engine Duck Database [[Duck Database]]"), "u", None).unwrap();
    repo.store().with(|c| {
        c.execute("INSERT INTO wiki_link VALUES (?, ?, 'Duck Database', NULL, 'wikilink', 1)", params![foreign.id, target.id])?;
        c.execute("INSERT INTO wiki_link VALUES (?, ?, 'Private reader', NULL, 'wikilink', 1)", params![target.id, foreign.id])?;
        Ok(())
    }).unwrap();
    let connections = repo.graph().connections(&target.id).unwrap();
    assert_eq!(connections.backlinks.len(), 3);
    assert!(connections.backlinks.iter().all(|c| c.page_id == src.id && c.target == "Reader"));
    assert!(connections.backlinks.iter().any(|c| c.anchor == "Details"));
    assert_eq!(connections.backlinks[0].context, body.lines().next().unwrap());
    assert_eq!(connections.mentions.iter().map(|c| c.line).collect::<Vec<_>>(), [2, 3, 14]);
    assert!(connections.mentions.iter().all(|c| c.page_id == src.id && !c.unresolved));
    assert_eq!(connections.outgoing.len(), 1);
    let ghost = &connections.outgoing[0];
    assert_eq!((&*ghost.page_id, &*ghost.target, &*ghost.anchor, ghost.line, ghost.unresolved),
        ("ghost:Missing", "Missing", "Draft", 1, true));
    let outgoing = repo.graph().connections(&src.id).unwrap().outgoing;
    assert_eq!(outgoing[0].page_id, target.id);
    assert_eq!(outgoing[0].target, "Engine");
    assert_eq!(outgoing[0].title, "Duck Database");
    assert_eq!(outgoing[0].anchor, "Details");
    assert!(!outgoing[0].unresolved);
}

#[test]
fn model_changes_invalidate_vectors_and_reject_inflight_old_batches() {
    let (repo, space) = repo();
    let page = repo.write_page(&space, page("Search", "lexical fallback remains available"), "u", None).unwrap();
    repo.configure_embedding(Some(("old", 2))).unwrap();
    let old: Vec<_> =
        repo.chunks_without_vectors("old", 64).unwrap().into_iter().map(|(id, _)| (id, vec![1.0, 0.0])).collect();
    repo.put_vectors("old", &old).unwrap();
    assert!(repo.search(&space, "unknown", Some(&[1.0, 0.0]), 5).unwrap().iter().any(|h| h.via.vector));
    repo.configure_embedding(Some(("new", 3))).unwrap();
    assert!(repo.put_vectors("old", &old).is_err());
    assert!(!repo.chunks_without_vectors("new", 64).unwrap().is_empty());
    let hits = repo.search(&space, "lexical fallback", Some(&[1.0, 0.0, 0.0]), 5).unwrap();
    assert_eq!(hits[0].page_id, page.id);
    assert!(!hits[0].via.vector);
    repo.configure_embedding(None).unwrap();
    assert_eq!(repo.search(&space, "lexical fallback", None, 5).unwrap()[0].page_id, page.id);
}

#[test]
fn index_is_separate_rebuildable_and_does_not_control_page_commit() {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::open_wiki(dir.path()).unwrap();
    let repo = WikiRepo::new_with_index_dir(store.clone(), &dir.path().join("cache"));
    let space = repo.ensure_space("global", "", "Wiki").unwrap().id;
    let saved = repo.write_page(&space, page("Durable", "authoritative content"), "u", None).unwrap();
    let count: i64 = store
        .with(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM information_schema.tables \
                 WHERE table_catalog = current_database() AND table_name='wiki_chunk'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(count, 0);
    assert!(dir.path().join("cache/wiki-index.duckdb").exists());
    // A rebuildable write failure is reported by indexing, never by authority save.
    repo.search_index()
        .store()
        .with(|c| {
            c.execute_batch("DROP TABLE wiki_chunk_vec")?;
            Ok(())
        })
        .unwrap();
    let updated = repo
        .write_page(
            &space,
            WikiPageInput { id: saved.id.clone(), ..page("Durable", "new authoritative content") },
            "u",
            None,
        )
        .unwrap();
    assert_eq!(updated.rev, 2);
    assert_eq!(repo.page(&saved.id).unwrap().unwrap().body, "new authoritative content");
}

#[test]
fn snippets_report_actual_window_lines_and_highlights() {
    let (repo, space) = repo();
    let body = (1..=200)
        .map(|i| {
            if i == 170 {
                "needle is here".to_owned()
            } else {
                format!("line {i} with enough text to form several chunks")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    repo.write_page(&space, page("Lines", &body), "u", None).unwrap();
    let hit = repo.search(&space, "needle", None, 5).unwrap().remove(0);
    assert!(hit.start_line <= 170 && hit.end_line >= 170);
    assert!(hit.start_line > 1);
    assert!(hit.highlights.iter().any(|(start, end)| {
        hit.snippet.chars().skip(*start as usize).take((end - start) as usize).collect::<String>() == "needle"
    }));
}

#[test]
fn lint_stale_review_respects_space_and_ignores_recent_pages() {
    let (repo, space) = repo();
    let old = repo.write_page(&space, page("Old claim", "Verify this claim"), "user", None).unwrap();
    let recent = repo.write_page(&space, page("Current claim", "Recently checked"), "user", None).unwrap();
    let other_space = repo.ensure_space("project", "other", "Other").unwrap();
    let other = repo.write_page(&other_space.id, page("Other project", "Private"), "user", None).unwrap();
    repo.store.with(|c| {
        c.execute("UPDATE wiki_page SET updated_at = epoch_ms(epoch_ms(now()) - 181::BIGINT * 86400000) WHERE id IN (?, ?)", params![old.id, other.id])?;
        Ok(())
    }).unwrap();
    let report = repo.lint(&space).unwrap();
    assert_eq!(report.stale.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), vec![old.id.as_str()]);
    assert!(!report.stale.iter().any(|p| p.id == recent.id));
}

#[test]
fn newer_wiki_schemas_remain_readable_without_initialization_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wiki.duckdb");
    let saved = {
        let store = Store::open(&path, MIGRATIONS, false).unwrap();
        let repo = WikiRepo::new_without_background(store, &dir.path().join("index"));
        let space = repo.ensure_space("global", "", "Personal").unwrap();
        repo.write_page(&space.id, page("Saved knowledge", "Keep reading this page"), "user", None).unwrap()
    };
    let mut newer = MIGRATIONS.to_vec();
    newer.push((newer.last().unwrap().0 + 1, "CREATE TABLE future_wiki_metadata (value INTEGER)"));
    drop(Store::open(&path, &newer, false).unwrap());
    let store = Store::open(&path, MIGRATIONS, false).unwrap();
    assert!(store.is_read_only());
    let repo = WikiRepo::new_without_background(store, &dir.path().join("reopened-index"));
    let space = repo.ensure_space("global", "", "Personal").unwrap();
    assert_eq!(repo.page(&saved.id).unwrap().unwrap().body, "Keep reading this page");
    assert!(repo.write_page(&space.id, page("Blocked edit", "No changes"), "user", None).is_err());
}
