import { describe, expect, it, vi } from "vitest";
import { createSearchController } from "./searchController.js";
import { createSearchState } from "../../stores/searchState.svelte.js";

describe("search controller", () => {
  it("rejects a result after the document context changes", async () => {
    const state = createSearchState();
    let sessionId = "A";
    const controller = createSearchController({ state, search: async () => ({ results: [], totalMatches: 0 }), getContext: () => ({ mounted: true, isPdf: true, sessionId, contentGeneration: 1 }), getPageOrder: () => [], setPageIndex: vi.fn(), tick: async () => {}, scrollToPage: vi.fn() });
    controller.start(); controller.setQuery("a"); sessionId = "B";
    await Promise.resolve();
    expect(state.results).toEqual([]);
    controller.destroy();
  });

  it("preserves the typed query in semantic mode without firing exact-match search", () => {
    const state = createSearchState();
    const exactSearch = vi.fn();
    const controller = createSearchController({ state, search: exactSearch, getContext: () => ({ mounted: true, isPdf: true, sessionId: "A", contentGeneration: 1 }), getPageOrder: () => [], setPageIndex: vi.fn(), tick: async () => {}, scrollToPage: vi.fn() });
    controller.start();

    controller.handleQueryEvent({ detail: { query: "neural", isSemanticMode: true } });

    expect(state.query).toBe("neural");
    expect(exactSearch).not.toHaveBeenCalled();
    controller.destroy();
  });

  it("M17: executes semantic search, jumps to matched page, and drops stale responses", async () => {
    const state = createSearchState();
    let sessionId = "doc-a";
    const setPageIndex = vi.fn();
    const scrollToPage = vi.fn();
    const semanticSearch = vi.fn(async () => [
      { page_index: 2, text: "İlgili paragraf", score: 0.91 },
      { page_index: 0, text: "İkinci paragraf", score: 0.72 },
    ]);
    const controller = createSearchController({
      state,
      search: vi.fn(),
      semanticSearch,
      getContext: () => ({ mounted: true, isPdf: true, sessionId, contentGeneration: 3 }),
      getPageOrder: () => [0, 1, 2],
      setPageIndex,
      tick: async () => {},
      scrollToPage,
    });
    controller.start();

    await controller.runSemanticSearch({ detail: "sözleşme maddesi" });

    expect(semanticSearch).toHaveBeenCalledWith("doc-a", 3, "sözleşme maddesi");
    expect(state.query).toBe("sözleşme maddesi");
    expect(state.totalMatches).toBe(2);
    expect(state.isSearching).toBe(false);
    expect(setPageIndex).toHaveBeenCalledWith(2);
    expect(scrollToPage).toHaveBeenCalledWith(2);

    // Stale semantic response after document switch is discarded
    let resolveLate;
    semanticSearch.mockImplementationOnce(() => new Promise((r) => { resolveLate = r; }));
    const pending = controller.runSemanticSearch({ detail: "late query" });
    sessionId = "doc-b";
    resolveLate([{ page_index: 1, text: "stale", score: 0.8 }]);
    await pending;
    expect(state.totalMatches).toBe(0);
    controller.destroy();
  });
});
