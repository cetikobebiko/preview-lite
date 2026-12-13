// Reading-order overlay state (Prompt 13B), shared by the panel's ReadingOrderEditor (which owns
// the draft) and every page's ReadingOrderLayer (which only draws it). Items belong to the session
// and content generation they were read for; a layer for another generation draws nothing.
function createReadingOrderState() {
  const state = $state({ active: false, sessionId: "", generation: 0, pages: {}, selectedId: null });
  return {
    get active() { return state.active; },
    get selectedId() { return state.selectedId; },
    show(sessionId, generation, pages) {
      state.active = true;
      state.sessionId = sessionId;
      state.generation = generation;
      state.pages = pages;
    },
    update(pages) {
      state.pages = pages;
    },
    hide() {
      state.active = false;
      state.pages = {};
      state.selectedId = null;
    },
    select(id) {
      state.selectedId = id ?? null;
    },
    itemsFor(sessionId, generation, pageIndex) {
      if (!state.active || state.sessionId !== sessionId || state.generation !== generation) return null;
      return state.pages[pageIndex] ?? null;
    },
  };
}

export const readingOrderState = createReadingOrderState();
