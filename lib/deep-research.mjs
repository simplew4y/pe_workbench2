export function parseDeepResearch(input) {
  const { researchMode, researchTarget } = input;
  if (researchMode !== undefined && !['standard', 'deep'].includes(researchMode)) {
    return { error: 'invalid researchMode' };
  }
  if (researchTarget === undefined) return researchMode === 'deep' ? { researchMode } : {};
  const { turnId, reviewId } = researchTarget ?? {};
  if (researchMode !== 'deep' || ![turnId, reviewId].every(value =>
    typeof value === 'string' && value.trim() && value.length <= 200)) {
    return { error: 'invalid researchTarget' };
  }
  return { researchMode, researchTarget: { turnId, reviewId } };
}
