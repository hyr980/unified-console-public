import assert from 'node:assert/strict';
import test from 'node:test';
import { GraphPhysics } from './graphPhysics.ts';

function makeGraph() {
  const graph = new GraphPhysics({
    ids: [11, 22],
    x: new Float64Array([10, 55]),
    y: new Float64Array([20, 40]),
    edges: [{ src: 11, dst: 22, weight: 1, kind: 'semantic' }],
  });
  for (let i = 0; graph.hasMotion; i++) {
    assert.ok(i < 30);
    graph.step(i * 16);
  }
  return graph;
}

test('drag pins a node and release moves it through a damped overshoot back to its starting position', () => {
  const graph = makeGraph();
  const x = graph.px[0], y = graph.py[0], neighborX = graph.px[1];
  graph.pinById(11, 800);
  graph.movePinned(x + 180, y - 90, 850);
  graph.step(900);
  assert.equal(graph.px[0], x + 180);
  assert.notEqual(graph.px[1], neighborX);
  graph.releasePinned(1000);
  graph.step(1000);
  assert.equal(graph.px[0], x + 180);
  graph.step(1080);
  assert.ok(graph.px[0] < x + 180 && graph.px[0] > x);
  graph.step(1160);
  assert.ok(graph.px[0] < x, 'passes the starting position before settling');
  for (let now = 1176; now < 1760; now += 16) graph.step(now);
  assert.equal(graph.px[0], x);
  assert.equal(graph.py[0], y);
  assert.equal(graph.hasMotion, false);
  assert.equal(graph.step(1800), false);
});

test('regrabbing a bouncing node preserves its original return point', () => {
  const graph = makeGraph();
  const x = graph.px[0], y = graph.py[0];
  graph.pinById(11, 800);
  graph.movePinned(x + 160, y, 900);
  graph.releasePinned(1000);
  graph.step(1100);
  graph.pinById(11, 1105);
  graph.movePinned(x - 200, y + 50, 1117);
  graph.releasePinned(1120);
  for (let now = 1120; now <= 1888; now += 16) graph.step(now);
  assert.equal(graph.px[0], x);
  assert.equal(graph.py[0], y);
  assert.equal(graph.hasMotion, false);
});


test('a long drag pushes unlinked nodes at its current position and leaves the old area to settle', () => {
  const graph = new GraphPhysics({
    ids: [1, 2, 3, 4, 5, 6],
    x: new Float64Array([0, -80, 50, 850, 1550, 3500]),
    y: new Float64Array([0, 0, 45, 0, 0, 3500]),
    edges: [{ src: 1, dst: 2, weight: 1, kind: 'semantic' }],
  });
  for (let i = 0; graph.hasMotion; i++) graph.step(i * 16);
  const homeX = [...graph.px], homeY = [...graph.py];
  const distance = (i) => Math.hypot(graph.px[i] - homeX[i], graph.py[i] - homeY[i]);
  const tick = (a, b) => { for (let time = a; time <= b; time += 16) graph.step(time); };
  graph.pinById(1, 490);
  graph.movePinned(homeX[2] - 20, homeY[2], 500);
  tick(516, 676);
  assert.ok(distance(2) > 10, 'a non-linked node is pushed near the grab point');
  assert.equal(distance(3), 0);
  graph.movePinned(homeX[3] - 20, homeY[3], 700);
  tick(716, 908);
  assert.ok(graph.px[3] > homeX[3] + 20, 'a distant node gives way on the side away from the dragged node');
  assert.ok(distance(1) > 20, 'the original semantic link still pulls gently');
  assert.equal(distance(4), 0);
  graph.movePinned(homeX[4] - 20, homeY[4], 930);
  tick(946, 1460);
  assert.ok(distance(4) > 20, 'the affected area follows a second long move');
  assert.ok(distance(3) < 0.5 && distance(2) < 0.5, 'previous areas relax while dragging continues');
  assert.equal(distance(5), 0);
  graph.releasePinned(1470);
  tick(1486, 2670);
  for (let i = 0; i < 6; i++) assert.equal(distance(i), 0);
  assert.equal(graph.hasMotion, false);
});

test('an exact overlap with a newly encountered node stays finite', () => {
  const graph = new GraphPhysics({
    ids: [1, 2], edges: [], x: new Float64Array([0, 700]), y: new Float64Array([0, 0]),
  });
  for (let i = 0; graph.hasMotion; i++) graph.step(i * 16);
  const x = graph.px[1], y = graph.py[1];
  graph.pinById(1, 500);
  graph.movePinned(x, y, 520);
  for (let t = 536; t <= 760; t += 16) graph.step(t);
  assert.ok(Number.isFinite(graph.px[1]) && Number.isFinite(graph.py[1]));
  assert.ok(Math.abs(graph.py[1] - y) > 10);
});

test('fast release carries pointer momentum, while a paused or cancelled release does not', () => {
  const graphs = ['fast', 'paused', 'cancelled'].map((mode) => {
    const graph = makeGraph();
    const x = graph.px[0], y = graph.py[0];
    graph.pinById(11, 500);
    graph.movePinned(x + 97, y, 600);
    graph.movePinned(x + 120, y, 619);
    const release = mode === 'paused' ? 800 : 620;
    graph.releasePinned(release, mode !== 'cancelled');
    assert.equal(graph.px[0], x + 120, 'no release snap');
    graph.step(release + 8);
    return graph.px[0] - x - 120;
  });
  assert.ok(graphs[0] > 0, 'a fast outward drag moves a little further before springing back');
  assert.ok(graphs[1] < 0 && graphs[2] < 0, 'a stopped or cancelled drag immediately starts returning');
  assert.ok(Math.abs(graphs[1] - graphs[2]) < 0.1);
});

test('fixed gesture keeps the primary spring frame-rate independent and nearby motion comparable', () => {
  function animate(frameMs) {
    const graph = makeGraph();
    const x = graph.px[0], y = graph.py[0];
    graph.pinById(11, 500);
    graph.movePinned(x + 150, y + 90, 500);
    for (let t = 500 + frameMs; t < 620; t += frameMs) graph.step(t);
    graph.step(620);
    const held = [...graph.px, ...graph.py];
    graph.releasePinned(620, false);
    for (let t = 620 + frameMs; t < 780; t += frameMs) graph.step(t);
    graph.step(780);
    return [...held, ...graph.px, ...graph.py];
  }
  const low = animate(1000 / 30);
  const high = animate(1000 / 144);
  for (const i of [0, 1, 2, 3, 4, 6]) assert.ok(Math.abs(low[i] - high[i]) < 1e-8);
  for (const i of [5, 7]) assert.ok(Math.abs(low[i] - high[i]) < 8, [low, high]);
});

test('a returning node sweeps neighbors between frames and does not disturb off-path nodes', () => {
  const graph = new GraphPhysics({
    ids: [1, 2, 3, 4], edges: [],
    x: new Float64Array([0, 450, 750, 450]),
    y: new Float64Array([0, 32, 25, 320]),
  });
  for (let i = 0; graph.hasMotion; i++) graph.step(i * 16);
  const homeX = [...graph.px], homeY = [...graph.py];
  graph.pinById(1, 500);
  graph.movePinned(homeX[0] + 1200, homeY[0], 520);
  graph.step(650);
  graph.releasePinned(800, false);
  assert.equal(graph.py[1], homeY[1]);
  // 100 ms without a rendered frame: the returning node now passed both
  // probes, and neither probe is close enough to its endpoint alone.
  graph.step(900);
  assert.ok(graph.px[0] < homeX[1] - 145);
  graph.step(916);
  assert.ok(graph.py[1] > homeY[1] + 3 && graph.py[2] > homeY[2] + 3);
  assert.equal(graph.px[3], homeX[3]);
  assert.equal(graph.py[3], homeY[3]);
  for (let t = 932; t < 2300; t += 16) graph.step(t);
  assert.deepEqual([...graph.px], homeX);
  assert.deepEqual([...graph.py], homeY);
  assert.equal(graph.hasMotion, false);
});
