import assert from 'node:assert/strict';
import test from 'node:test';
import { GraphPhysics3D } from './graphPhysics3D.ts';
import {
  fitCamera3D,
  getCameraBasis3D,
  intersectPlane3D,
  orbitCamera3D,
  panCamera3D,
  projectPoint3D,
  rayFromScreen3D,
  zoomCamera3DAtCursor,
} from './graphCamera3D.ts';

test('3D physics is completely idle at rest (no whole-graph continuous physics)', () => {
  const g = new GraphPhysics3D({
    ids: [1, 2, 3],
    x: new Float32Array([0, 120, -90]),
    y: new Float32Array([10, -40, 80]),
    z: new Float32Array([-30, 60, 140]),
    edges: [{ src: 1, dst: 2, weight: 0.9, kind: 'semantic' }],
  });
  assert.equal(g.hasMotion, false);
  assert.equal(g.step(100), false);
  assert.deepEqual(g.getPosition(0), { x: 0, y: 10, z: -30 });
});

test('3D node drag moves node, pushes nearby nodes along fast sweep & return path, and settles back to exact semantic home', () => {
  const g = new GraphPhysics3D({
    ids: [1, 2, 3, 4, 5],
    x: new Float32Array([0, -70, 320, 680, 2200]),
    y: new Float32Array([0, 0, 24, 18, 2200]),
    z: new Float32Array([0, 10, 15, -12, 2200]),
    edges: [{ src: 1, dst: 2, weight: 0.95, kind: 'semantic' }],
  });
  const homes = [0, 1, 2, 3, 4].map((i) => g.getHome(i));
  const distFromHome = (i) => {
    const p = g.getPosition(i);
    const h = homes[i];
    return Math.hypot(p.x - h.x, p.y - h.y, p.z - h.z);
  };

  g.pinById(1, 500);
  // Fast drag sweep jumping straight past node 3 (#3 at x=320) and node 4 (#4 at x=680) in one move!
  g.movePinned(1050, 0, 0, 520);
  g.step(536);
  g.step(552);
  assert.equal(g.getPosition(0).x, 1050);
  assert.ok(distFromHome(2) > 1.5, 'fast drag sweep must push nearby node #3 along the drag path');
  assert.ok(distFromHome(3) > 1.5, 'fast drag sweep must push nearby node #4 along the drag path');
  assert.equal(distFromHome(4), 0, 'far off-path node #5 must remain untouched');

  // Let swept nodes settle while dragged node stays held far away
  for (let t = 568; t <= 1600; t += 16) g.step(t);
  assert.ok(distFromHome(2) < 0.5 && distFromHome(3) < 0.5, 'passed nodes return to home while drag continues');

  // Release: returning node sweeps back through #4 and #3 in 3D
  g.releasePinned(1620, false);
  // Simulate a 100ms frame gap so return sweeps across both nodes between frames
  g.step(1720);
  g.step(1736);
  assert.ok(distFromHome(2) > 1.0 || distFromHome(3) > 1.0, 'fast return must push nearby nodes along return path');
  assert.equal(distFromHome(4), 0, 'off-path node stays undisturbed during return');

  // Eventually settles completely to exact semantic home with hasMotion === false
  for (let t = 1752; t <= 3500; t += 16) g.step(t);
  for (let i = 0; i < 5; i++) {
    assert.deepEqual(g.getPosition(i), homes[i], `node ${i} must settle to exact semantic home`);
  }
  assert.equal(g.hasMotion, false);
  assert.equal(g.step(3600), false);
});

test('3D re-grabbing a rebounding node preserves original semantic anchor', () => {
  const g = new GraphPhysics3D({
    ids: [10],
    x: new Float32Array([42]),
    y: new Float32Array([-18]),
    z: new Float32Array([77]),
    edges: [],
  });
  const home = g.getHome(0);
  g.pinById(10, 100);
  g.movePinned(260, 80, -40, 150);
  g.releasePinned(200, true);
  g.step(260);
  g.pinById(10, 270);
  g.movePinned(-190, 140, 220, 300);
  g.releasePinned(320, false);
  for (let t = 336; t <= 1800; t += 16) g.step(t);
  assert.deepEqual(g.getPosition(0), home);
  assert.equal(g.hasMotion, false);
});

test('3D wheel zoom keeps the 3D point under the cursor pixel-locked (exact zoom anchor)', () => {
  const width = 1280;
  const height = 720;
  const cam = fitCamera3D([-300, 300], [-200, 200], [-250, 250], width / height);

  // Pick an off-center cursor position (sx, sy)
  const sx = 930;
  const sy = 210;
  const basis = getCameraBasis3D(cam);
  const ray = rayFromScreen3D(cam, sx, sy, width, height);
  const anchorWorld = intersectPlane3D(ray.origin, ray.dir, cam.target, basis.forward);
  assert.ok(anchorWorld, 'cursor ray must intersect target plane');

  // Verify anchor projects to (sx, sy) before zoom
  const before = projectPoint3D(cam, anchorWorld, width, height);
  assert.ok(Math.hypot(before.sx - sx, before.sy - sy) < 1e-4);

  // Zoom in and zoom out at cursor
  const zoomedIn = zoomCamera3DAtCursor(cam, sx, sy, width, height, 0.72, null);
  const afterIn = projectPoint3D(zoomedIn, anchorWorld, width, height);
  assert.ok(
    Math.hypot(afterIn.sx - sx, afterIn.sy - sy) < 1e-4,
    `zoom-in anchor drifted: got (${afterIn.sx}, ${afterIn.sy}), expected (${sx}, ${sy})`,
  );
  assert.ok(getCameraBasis3D(zoomedIn).distance < basis.distance);

  const zoomedOut = zoomCamera3DAtCursor(zoomedIn, sx, sy, width, height, 1.45, null);
  const afterOut = projectPoint3D(zoomedOut, anchorWorld, width, height);
  assert.ok(
    Math.hypot(afterOut.sx - sx, afterOut.sy - sy) < 1e-4,
    `zoom-out anchor drifted: got (${afterOut.sx}, ${afterOut.sy}), expected (${sx}, ${sy})`,
  );

  // Also test anchoring on a specific hovered 3D node off the target plane
  const nodeWorld = { x: 140, y: 85, z: 95 };
  const nodeProj = projectPoint3D(cam, nodeWorld, width, height);
  const zoomedOnNode = zoomCamera3DAtCursor(cam, nodeProj.sx, nodeProj.sy, width, height, 0.65, nodeWorld);
  const nodeAfter = projectPoint3D(zoomedOnNode, nodeWorld, width, height);
  assert.ok(
    Math.hypot(nodeAfter.sx - nodeProj.sx, nodeAfter.sy - nodeProj.sy) < 1e-4,
    `hovered node anchor drifted: got (${nodeAfter.sx}, ${nodeAfter.sy}), expected (${nodeProj.sx}, ${nodeProj.sy})`,
  );
});

test('3D orbit preserves distance and pan preserves camera direction', () => {
  const cam = fitCamera3D([-200, 200], [-200, 200], [-200, 200], 16 / 9);
  const d0 = getCameraBasis3D(cam).distance;
  const orbited = orbitCamera3D(cam, 140, -60, 1280, 720);
  const d1 = getCameraBasis3D(orbited).distance;
  assert.ok(Math.abs(d1 - d0) < 1e-6, 'orbit must keep constant distance from target');
  assert.deepEqual(orbited.target, cam.target, 'orbit must keep target fixed');

  const b0 = getCameraBasis3D(orbited);
  const panned = panCamera3D(orbited, 80, -50, 1280, 720);
  const b1 = getCameraBasis3D(panned);
  assert.ok(Math.abs(b1.distance - b0.distance) < 1e-6, 'pan must preserve distance');
  assert.ok(
    Math.hypot(b1.forward.x - b0.forward.x, b1.forward.y - b0.forward.y, b1.forward.z - b0.forward.z) < 1e-6,
    'pan must preserve camera view direction',
  );
});

test('3D fitCamera3D handles empty and single-node graphs safely', () => {
  const emptyCam = fitCamera3D([], [], [], 16 / 9);
  assert.ok(Number.isFinite(emptyCam.position.z) && emptyCam.position.z > 0);
  const singleCam = fitCamera3D([12], [-5], [30], 16 / 9);
  assert.deepEqual(singleCam.target, { x: 12, y: -5, z: 30 });
  assert.ok(getCameraBasis3D(singleCam).distance >= 100);
});

import { interpolateCamera3D } from './graphCamera3D.ts';
import { wheelScale, easingStep } from './graphMotion.ts';

test('pole overtravel does not trap reverse movement on the next incremental drag', () => {
  const home = fitCamera3D([], [], [], 1);
  for (const sign of [1, -1]) {
    const pole = orbitCamera3D(home, 0, sign * 4000, 900, 600);
    const back = orbitCamera3D(pole, 0, -sign * 3, 900, 600);
    assert.ok(Math.abs(back.position.y) < Math.abs(pole.position.y));
    assert.ok(Math.abs(getCameraBasis3D(back).distance - 900) < 1e-6);
  }
});

test('reset halfway from opposite direction preserves radius and follows short arc at yaw seam', () => {
  const home = fitCamera3D([], [], [], 1);
  const opposite = { ...home, position: {x:0,y:0,z:-900} };
  const mid = interpolateCamera3D(opposite, home, .5);
  assert.ok(Math.abs(getCameraBasis3D(mid).distance-900)<1e-6);
  const a = orbitCamera3D(opposite, -10, 0, 900, 600);
  const b = orbitCamera3D(opposite, 10, 0, 900, 600);
  assert.ok(interpolateCamera3D(a,b,.5).position.z < -899);
  assert.deepEqual(interpolateCamera3D(a,home,1),home);
});

test('zoom anchor stays under cursor throughout flight; motion timing independent of refresh rate', () => {
  const cam = fitCamera3D([0,80],[10,100],[30,-20], 1.5);
  const point = {x:50,y:60,z:0};
  const p = projectPoint3D(cam, point, 900, 600);
  const dest = zoomCamera3DAtCursor(cam,p.sx,p.sy,900,600,.55,point);
  for (const t of [.1, .3, .5, .9]) {
    const q = projectPoint3D(interpolateCamera3D(cam,dest,t),point,900,600);
    assert.ok(Math.hypot(p.sx-q.sx,p.sy-q.sy)<1e-6);
  }
  assert.ok(Math.abs(wheelScale(1,0,600)**100-wheelScale(100,0,600))<1e-9);
  assert.ok(Math.abs((1-easingStep(1000/60,88))**6-(1-easingStep(1000/120,88))**12)<1e-9);
});

test('wide viewport diagonal drags have equal angular scale', () => {
  const start = fitCamera3D([], [], [], 3);
  const { position: p } = orbitCamera3D(start, 60, 60, 1800, 600);
  assert.ok(Math.abs(Math.atan2(-p.x, p.z) - Math.asin(p.y / 900)) < 1e-7);
});
