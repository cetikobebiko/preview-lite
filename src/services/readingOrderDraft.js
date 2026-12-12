// Reading-order draft (Prompt 13B): pure helpers over one page's items as the backend lists them
// (`a11y_tagging::reading_order::ReadingOrderItem`, depth-first order). A move swaps an item with
// its adjacent sibling (`previousSibling` / `nextSibling`, which the backend only sets when the
// sibling is next to it in the parent's /K and has content on the same page). The swap moves both
// subtrees, renumbers the page and records the backend move `{ parent, first, second }`.

function subtreeEnd(items, index) {
  const depth = items[index].depth;
  let end = index + 1;
  while (end < items.length && items[end].depth > depth) end += 1;
  return end;
}

function renumber(items) {
  return items.map((item, index) => (item.order === index + 1 ? item : { ...item, order: index + 1 }));
}

/**
 * Swaps the item `id` with its previous (`direction < 0`) or next sibling. Returns
 * `{ items, move }`, or `null` when there is no such sibling on the page.
 */
export function swapWithSibling(items, id, direction) {
  const index = items.findIndex((item) => item.id === id);
  if (index < 0) return null;
  const item = items[index];
  const siblingId = direction < 0 ? item.previousSibling : item.nextSibling;
  if (!siblingId || !item.parentId) return null;
  const siblingIndex = items.findIndex((candidate) => candidate.id === siblingId);
  if (siblingIndex < 0) return null;
  const [firstIndex, secondIndex] = direction < 0 ? [siblingIndex, index] : [index, siblingIndex];
  const firstEnd = subtreeEnd(items, firstIndex);
  // The two subtrees must be next to each other in the list (they are when the backend says the
  // items are adjacent siblings with content on this page).
  if (firstEnd !== secondIndex) return null;
  const secondEnd = subtreeEnd(items, secondIndex);
  const first = items[firstIndex];
  const second = items[secondIndex];
  const reordered = [
    ...items.slice(0, firstIndex),
    ...items.slice(secondIndex, secondEnd),
    ...items.slice(firstIndex, firstEnd),
    ...items.slice(secondEnd),
  ];
  const before = first.previousSibling;
  const after = second.nextSibling;
  const relinked = reordered.map((candidate) => {
    if (candidate.id === second.id) return { ...candidate, previousSibling: before, nextSibling: first.id };
    if (candidate.id === first.id) return { ...candidate, previousSibling: second.id, nextSibling: after };
    if (before && candidate.id === before) return { ...candidate, nextSibling: second.id };
    if (after && candidate.id === after) return { ...candidate, previousSibling: first.id };
    return candidate;
  });
  return {
    items: renumber(relinked),
    move: { parent: item.parentId, first: first.id, second: second.id },
  };
}

/**
 * Moves `draggedId` to the place of `targetId`, a sibling on the same page, through adjacent
 * swaps. Returns `{ items, moves }`, or `null` when the target is not a reachable sibling.
 */
export function moveOnto(items, draggedId, targetId) {
  if (!draggedId || draggedId === targetId) return null;
  for (const direction of [-1, 1]) {
    // Walk the sibling chain from the dragged item; the target must be on it.
    let steps = 0;
    let cursor = items.find((item) => item.id === draggedId);
    const seen = new Set();
    while (cursor && !seen.has(cursor.id)) {
      seen.add(cursor.id);
      const next = direction < 0 ? cursor.previousSibling : cursor.nextSibling;
      if (!next) break;
      steps += 1;
      if (next === targetId) {
        let current = items;
        const moves = [];
        for (let step = 0; step < steps; step += 1) {
          const result = swapWithSibling(current, draggedId, direction);
          if (!result) return null;
          current = result.items;
          moves.push(result.move);
        }
        return { items: current, moves };
      }
      cursor = items.find((item) => item.id === next);
    }
  }
  return null;
}

/** The edit the backend takes, from accumulated moves and per-page tab choices. */
export function readingOrderEdit(moves, tabs) {
  return {
    moves: moves.map(({ parent, first, second }) => ({ parent, first, second })),
    tabs: Object.entries(tabs)
      .map(([pageIndex, order]) => ({ pageIndex: Number(pageIndex), order }))
      .sort((a, b) => a.pageIndex - b.pageIndex),
  };
}

/** Human label of an item: its mapped (standard) type, with the raw type when it differs. */
export function itemLabel(item) {
  const mapped = item.mappedType ?? item.structureType;
  return mapped === item.structureType ? mapped : `${mapped} (${item.structureType})`;
}
