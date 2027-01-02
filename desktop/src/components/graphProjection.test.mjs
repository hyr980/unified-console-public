import test from 'node:test';
import assert from 'node:assert/strict';
import { projectionScale, graphCoordinate } from './graphProjection.ts';

test('one linear projection keeps distances proportional on every axis in both canvases', () => {
  const points = [[-6,1,2], [6,-1,-2], [1,.1,.2], [-1,-.1,-.2], [0,0,0]];
  const k = projectionScale(points.map(xyz => ({xyz})));
  for (const [extent, dim] of [[1000,2], [560,3]]) {
    const render = p => p.slice(0, dim).map(v => graphCoordinate(.5 + v*k, extent));
    const distance = (p,q) => Math.hypot(...p.slice(0,dim).map((v,i)=>v-q[i]));
    for (const a of points) for (const b of points) {
      const actual = distance(render(a),render(b));
      const expected = distance(a,b)*2*extent*k;
      assert.ok(Math.abs(actual-expected)<1e-9);
    }
  }
  assert.ok(Math.max(...points.map(a=>Math.hypot(...a)*k))<.46);
});

test('empty and coincident projections remain centered without jitter', () => {
  for (const points of [[], [{xyz:[0,0,0]}]]) {
    const k = projectionScale(points);
    assert.ok(Number.isFinite(k));
    assert.equal(graphCoordinate(.5 + 0*k, 560), 0);
  }
});
