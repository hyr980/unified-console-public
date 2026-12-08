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
  graph.pinById(11);
  graph.movePinned(x + 180, y - 90);
  graph.step(900);
  assert.equal(graph.px[0], x + 180);
  assert.notEqual(graph.px[1], neighborX);
  graph.releasePinned(1000);
  graph.reheat(0.45);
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
  graph.pinById(11);
  graph.movePinned(x + 160, y);
  graph.releasePinned(1000);
  graph.step(1100);
  graph.pinById(11);
  graph.movePinned(x - 200, y + 50);
  graph.releasePinned(1120);
  for (let now = 1120; now <= 1888; now += 16) graph.step(now);
  assert.equal(graph.px[0], x);
  assert.equal(graph.py[0], y);
  assert.equal(graph.hasMotion, false);
});


test('both a linked node and a close unlinked node lag and rebound after release', () => {
  const graph = new GraphPhysics({
    ids: [1, 2, 3, 4],
    x: new Float64Array([0, 100, 25, 1600]),
    y: new Float64Array([0, 0, 45, 1600]),
    edges: [{ src: 1, dst: 2, weight: 1, kind: 'semantic' }],
  });
  for (let i = 0; graph.hasMotion; i++) graph.step(i * 16);
  const home = [...graph.px];
  graph.pinById(1);
  graph.movePinned(home[0] + 160, graph.py[0]);
  graph.reheat(0.55);
  for (let time = 500; time <= 612; time += 16) graph.step(time);
  const pulled = [...graph.px];
  assert.ok(pulled[1] - home[1] > 20);
  assert.ok(pulled[2] - home[2] > 10);
  assert.ok(Math.abs(pulled[3] - home[3]) < 2);

  graph.releasePinned(700);
  graph.step(800);
  assert.ok(graph.px[1] < pulled[1] && graph.px[1] > home[1]);
  assert.ok(graph.px[2] < pulled[2] && graph.px[2] > home[2]);
  graph.step(930);
  assert.ok(graph.px[1] < home[1] && graph.px[2] < home[2]);
  graph.step(1240);
  assert.equal(graph.px[0], home[0]);
  assert.equal(graph.hasMotion, true, 'neighbors can continue after the dragged node stopped');
  graph.step(1450);
  assert.equal(graph.px[1], home[1]);
  assert.equal(graph.px[2], home[2]);
  assert.equal(graph.hasMotion, false);
});
