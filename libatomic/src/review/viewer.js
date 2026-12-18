(() => {
  'use strict';
  const data = JSON.parse(document.getElementById('review-data').textContent);
  const report = data.view;
  const graph = report.graph;
  const decision = data.review_decision;
  const degradationAcceptances = new Map((decision?.evaluation.passes || []).flatMap(pass=>pass.accepted_degradations.map(entry=>[entry.issue,entry])));
  const acceptedFor = reference => (decision?.issues || []).filter(issue=>issue.reference===reference && degradationAcceptances.has(issue.id)).map(issue=>({issue,acceptance:degradationAcceptances.get(issue.id)}));
  const viewSnapshot = report.view_snapshot;
  const viewComparison = report.view_comparison;
  const comparisonBefore = viewComparison?.before || viewComparison?.from;
  const comparisonAfter = viewComparison?.after || viewComparison?.to;
  const viewConformance = viewComparison?.conformance || viewSnapshot?.conformance;
  const comparedFiles = new Map((viewComparison?.files || []).map(file=>[file.source_ref,file]));
  const regions = data.regions;
  const visuals = data.visuals || null;
  const byId = new Map(graph.nodes.map(node => [node.id, node]));
  const findings = new Map(graph.findings.map(finding => [finding.number, finding]));
  const snapshots = new Map(data.sources.map(source => [source.change + '\0' + source.path, source]));
  const passes = new Map(graph.passes.map(pass => [pass.pass, pass]));
  const metricId = node => 'metric.' + node.properties.observation.metric.replaceAll('_', '-');
  const metricCards = new Map(data.metric_cards.map(card => ['metric.' + card.metric.replaceAll('_', '-'), card]));
  const auditCards = new Map(data.audit_cards.map(card => [card.id, card]));
  const risk = graph.risk;
  const riskRules = new Map((risk?.model?.rules || []).map(rule => [rule.id, rule]));
  const sections = ['summary', 'slop', 'conformance', 'risk'];
  const rememberedFiles = { slop: null, risk: null };
  const rememberedFocus = { slop: null, risk: null };
  const state = { pass: 'summary', file: null, focus: null, intent: null, criterion: null, criterionRegion: null, query: '', filter: viewSnapshot ? 'all' : 'concerns' };
  const fileKeyOf = (path, change) => path + '\0' + change;
  const changes = new Map(report.changes.map(change => [change.hash, change]));
  const regionsById = new Map(regions.map(r => [r.id, r]));
  const fileEntriesMap = new Map();
  for (const region of regions) {
    const key = fileKeyOf(region.path, region.change);
    if (!fileEntriesMap.has(key)) {
      fileEntriesMap.set(key, {
        key,
        path: region.path,
        change: region.change,
        regions: [],
        regionIds: new Set(),
        subjects: new Set(),
        findingsSet: new Set(),
        metricsSet: new Set(),
        impact: [],
        impactKeys: new Set(),
        diffCache: undefined
      });
    }
    const entry = fileEntriesMap.get(key);
    entry.regions.push(region);
    entry.regionIds.add(region.id);
    for (const s of region.subjects) entry.subjects.add(s);
    for (const f of region.findings) entry.findingsSet.add(f);
    for (const m of region.metrics) entry.metricsSet.add(m);
    for (const item of region.impact) {
      const ik = item.kind === 'changed_function'
        ? `fn:${item.function.id}`
        : `call:${item.kind}:${item.call.caller}:${item.call.callee}:${item.call.location.start_line}`;
      if (!entry.impactKeys.has(ik)) {
        entry.impactKeys.add(ik);
        entry.impact.push({ item, region });
      }
    }
  }
  const fileEntries = Array.from(fileEntriesMap.values()).map(entry => {
    entry.regions.sort((a, b) => (a.start_line || 0) - (b.start_line || 0) || (a.end_line || 0) - (b.end_line || 0) || a.id.localeCompare(b.id));
    entry.findings = [...entry.findingsSet].sort((a, b) => a - b);
    entry.metrics = [...entry.metricsSet];
    return entry;
  });
  const fileEntryByKey = new Map(fileEntries.map(entry => [entry.key, entry]));
  const criterionFindings=new Map();
  for(const finding of graph.findings)for(const id of finding.related_criteria) {
    if(!criterionFindings.has(id))criterionFindings.set(id,new Set());
    criterionFindings.get(id).add(finding.number);
  }
  const intentCatalog = new Map((viewConformance?.intents || []).map(intent=>[intent.id,{...intent,scoped:true,criteria:[]}]));
  for(const criterion of graph.criteria) {
    if(!intentCatalog.has(criterion.intent)) {
      const linked=(viewConformance?.changes || []).flatMap(change=>change.intent_context.plans || []).map(plan=>plan.intent).find(intent=>intent && (criterion.intent===intent.id || criterion.intent.endsWith(':'+intent.uid)));
      const traced=(visuals?.conformance_trace?.intents || []).find(intent=>intent.id===criterion.intent);
      intentCatalog.set(criterion.intent,{id:criterion.intent,human_key:linked?.id || traced?.human_key || criterion.intent,title:linked?.title || traced?.title || 'Change-linked intent',description:traced?.description || null,priority:traced?.priority || null,status:traced?.status || '',view:null,scoped:false,criteria:[]});
    }
    intentCatalog.get(criterion.intent).criteria.push({...criterion,navigation_findings:[...new Set([...criterion.findings,...(criterionFindings.get(criterion.id) || [])])]});
  }
  const $ = id => document.getElementById(id);
  const el = (tag, className, text) => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  };
  const button = (text, action, className = '') => {
    const node = el('button', className, text);
    node.type = 'button';
    node.addEventListener('click', action);
    return node;
  };
  const SVG_NS = 'http://www.w3.org/2000/svg';
  const svgEl = (tag, attrs = {}, text) => {
    const node = document.createElementNS(SVG_NS, tag);
    for (const [key, value] of Object.entries(attrs)) if (value !== undefined && value !== null) node.setAttribute(key, String(value));
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  };
  const clip = (text, max) => {
    const str = String(text || '');
    return str.length <= max ? str : str.slice(0, Math.max(1, max - 1)) + '…';
  };
  const interactive = (node, label, action) => {
    node.setAttribute('tabindex', '0');
    node.setAttribute('role', 'button');
    node.setAttribute('aria-label', label);
    node.addEventListener('click', action);
    node.addEventListener('keydown', event => { if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); action(); } });
    return node;
  };
  function resolveFocusFromRegion(regionId) {
    const r = regionsById.get(regionId);
    if (!r) return null;
    return {
      fileKey: fileKeyOf(r.path, r.change),
      regionId: r.id,
      side: r.side,
      startLine: r.start_line || null,
      endLine: r.end_line || r.start_line || null,
      label: regionName(r),
      nodeId: null
    };
  }
  function jumpTo({ pass, fileKey = null, regionId = null, path = null, startLine = null, endLine = null, side = null, label = null, nodeId = null, criterionId = null, intentId = null, query = '', filter = null }) {
    state.query = query;
    $('search').value = query;
    const fromRegion = regionId ? resolveFocusFromRegion(regionId) : null;
    let targetFileKey = fileKey || fromRegion?.fileKey || null;
    if (!targetFileKey && path) {
      const candidate = fileEntries.find(e => e.path === path && (pass !== 'risk' || e.impact.length > 0 || e.findings.some(n => inPass(findings.get(n), 'risk'))))
        || fileEntries.find(e => e.path === path);
      targetFileKey = candidate?.key || null;
    }
    const targetEntry = targetFileKey ? fileEntryByKey.get(targetFileKey) : null;
    let nextFocus = null;
    if (targetEntry && (fromRegion || startLine || label || nodeId)) {
      const useRegionLines = !startLine && fromRegion && fromRegion.fileKey === targetFileKey;
      nextFocus = {
        fileKey: targetFileKey,
        regionId: fromRegion && fromRegion.fileKey === targetFileKey ? fromRegion.regionId : null,
        side: side || (useRegionLines ? fromRegion.side : 'after'),
        startLine: startLine || (useRegionLines ? fromRegion.startLine : null),
        endLine: endLine || startLine || (useRegionLines ? fromRegion.endLine : null),
        label: label || (useRegionLines ? fromRegion.label : null),
        nodeId: nodeId || null
      };
    }
    if (pass === 'slop' && filter) {
      state.filter = filter;
      $('region-filter').value = filter;
    } else if (pass === 'slop' && targetEntry) {
      if (!targetEntry.findings.some(n => inPass(findings.get(n), 'slop')) && state.filter === 'concerns') {
        state.filter = 'all';
        $('region-filter').value = 'all';
      }
    }
    if (criterionId) {
      const crit = graph.criteria.find(c => c.id === criterionId);
      if (crit) state.intent = crit.intent;
      state.criterion = criterionId;
      state.criterionRegion = null;
    } else if (intentId) {
      state.intent = intentId;
      const intent = intentCatalog.get(intentId);
      state.criterion = intent?.criteria[0]?.id || null;
      state.criterionRegion = null;
    }
    if (targetFileKey && pass in rememberedFiles) {
      rememberedFiles[pass] = targetFileKey;
      rememberedFocus[pass] = nextFocus;
    }
    activate(pass, targetFileKey, nextFocus);
  }
  const title = text => String(text || '').replaceAll('_', ' ').replace(/^./, c => c.toUpperCase());
  const shown = value => value === null || value === undefined ? 'unavailable' : String(value);
  const badge = (text, value = text) => el('span', 'badge ' + String(value).toLowerCase().replace(/[^a-z]/g, ''), text);
  const detail = (label, content) => {
    const node = el('details', 'coverage');
    node.append(el('summary', '', label), content);
    return node;
  };
  const definition = (entries) => {
    const list = el('dl');
    for (const [name, value] of entries) list.append(el('dt', '', name), el('dd', '', value));
    return list;
  };
  const cardCallout = (id, text) => button(text || id, () => showCard(id, true), 'card-callout');
  const location = region => region.start_line ? `Lines ${region.start_line}–${region.end_line} · ${viewSnapshot ? 'snapshot' : region.side}` : 'File-level observation · range unavailable';
  const regionName = region => {
    const subjects = region.subjects.filter(subject => subject !== region.path);
    return subjects.length > 1 ? subjects.length + ' source subjects' : subjects[0] || 'File-level facts';
  };
  const inPass = (finding, pass) => finding.passes.includes(pass === 'slop' ? 'anti_slop' : pass === 'risk' ? 'blast_radius_risk' : 'intent_conformance');
  const regionFindings = region => region.findings.map(number => findings.get(number)).filter(Boolean);
  const numberText = region => region.findings.map(number => 'F' + number).join(', ');

  function describeValue(value) {
    if (value.status === 'measured') return shown(value.value);
    return value.status === 'not_applicable' ? 'N/A' : 'Unavailable';
  }
  function isAbsent(value) {
    return value.status === 'not_applicable' && ['File is absent in this revision', 'Subject is not present in this revision'].includes(value.reason);
  }
  function changeText(node) {
    if (viewSnapshot) return 'Snapshot value; no comparison';
    const observation = node.properties.observation;
    if (typeof node.properties.delta === 'number') return (node.properties.delta > 0 ? '+' : '') + node.properties.delta;
    if (isAbsent(observation.before) && observation.after.status === 'measured') return 'New subject';
    if (isAbsent(observation.after) && observation.before.status === 'measured') return 'Removed subject';
    return 'Not comparable';
  }
  function changed(node) {
    if (!node) return false;
    const value = node.properties.observation;
    return typeof node.properties.delta === 'number' ? node.properties.delta !== 0 :
      (isAbsent(value.before) && value.after.status === 'measured') || (isAbsent(value.after) && value.before.status === 'measured');
  }

  function showCard(id, focus = false) {
    if (state.pass === 'summary') activate(riskRules.has(id) ? 'risk' : 'slop');
    const host = $('card-content');
    host.replaceChildren();
    if (!Array.from($('card-picker').options).some(option => option.value === id)) {
      const option = el('option', '', id);
      option.value = id;
      $('card-picker').append(option);
    }
    $('card-picker').value = id;
    const audit = auditCards.get(id), metric = metricCards.get(id), rule = riskRules.get(id);
    const heading = el('h2', '', audit?.title || metric?.title || (rule ? 'Change-risk rule' : 'Engineering rule'));
    heading.tabIndex = -1;
    host.append(el('p', 'card-id', id), heading);
    if (audit) {
      host.append(el('p', '', audit.question), definition([
        ['Supported patterns', data.patterns[id] || 'See the finding evidence'],
        ['Evidence to inspect', audit.evidence], ['Exceptions and limits', audit.exceptions]
      ]));
      const checks = graph.nodes.filter(node => node.kind === 'check' && node.properties.rule === id);
      const count = status => checks.filter(node => node.properties.status === status).length;
      host.append(el('p', 'muted', `${count('completed')} completed · ${count('skipped')} skipped · ${count('error')} errors`));
      host.append(detail('Exact check coverage', el('pre', '', checks.map(node => `${node.properties.path}: ${node.properties.status}\n${node.properties.detail}`).join('\n\n'))));
    } else if (metric) {
      host.append(definition([
        ['Definition', metric.definition], ['Scope and unit', `${metric.scope} · ${metric.unit}`],
        ['How to interpret it', metric.interpretation], ['Exceptions', metric.exceptions]
      ]));
      const nodes = graph.nodes.filter(node => node.kind === 'metric' && metricId(node) === id);
      const measured = nodes.filter(node => ['before', 'after'].some(side => node.properties.observation[side].status === 'measured')).length;
      host.append(el('p', 'muted', `${nodes.length} observations; ${measured} have a numeric value. These are measurements, not findings.`));
      const conventions = [...new Set(nodes.map(node => node.properties.convention).filter(Boolean))];
      host.append(el('p', 'muted', `Counting convention: ${conventions.join(', ') || 'not reported'}. Unavailable values are never zero baselines.`));
      const samples = nodes.map(node => {
        const item = node.properties, sample = item.observation;
        const value = side => describeValue(sample[side]) + (sample[side].reason ? ' — ' + sample[side].reason : '');
        const location = side => item[side + '_location'] ? `${item[side + '_location'].start_line}–${item[side + '_location'].end_line}` : 'no recorded range';
        return viewSnapshot ? `${viewSnapshot.view} @ ${viewSnapshot.state} · ${item.path}\n${sample.subject}\nSnapshot (${location('after')}): ${value('after')}` : `${item.change} · ${item.path}\n${sample.subject}\nBefore (${location('before')}): ${value('before')}\nAfter (${location('after')}): ${value('after')}\n${changeText(node)}`;
      });
      host.append(detail('All recorded observations', el('pre', '', samples.join('\n\n') || 'No recorded observations for this metric in the selected scope.')));
    } else if (rule) {
      host.append(badge(title(rule.level), rule.level), el('p', '', rule.reason));
      host.append(el('p', 'muted', `${risk.model.model}: Atomic review-priority policy, not defect probability or a confirmed bug.`));
      host.append(detail('Expanded threshold profile', el('pre', '', data.profile_json || 'Profile not exported')));
      host.append(detail('Recorded references', el('pre', '', rule.references.join('\n'))));
    } else {
      const finding = graph.findings.find(item => item.finding.requirement_or_rule.id === id);
      host.append(el('p', '', finding?.finding.requirement_or_rule.explanation || 'No definition was supplied for this rule.'));
    }
    if (focus) heading.focus();
  }

  function findingBlock(number) {
    const item = findings.get(number), finding = item.finding;
    const host = el('article', 'finding');
    host.dataset.finding=String(number);
    const heading = el('h3');
    heading.append(el('span', 'finding-number', 'F' + number), el('span', '', finding.summary), badge(title(finding.severity), finding.severity));
    if (item.comparison) heading.append(badge(title(item.comparison.status),item.comparison.status));
    if(acceptedFor(item.id).length)heading.append(badge('Accepted degradation','changed'));
    host.append(heading);
    const links = el('div', 'callouts');
    links.append(cardCallout(finding.requirement_or_rule.id, 'Audit: ' + (auditCards.get(finding.requirement_or_rule.id)?.title || finding.requirement_or_rule.id)));
    host.append(links, el('p', 'region-meta', viewComparison ? `Confidence: ${title(finding.confidence)} · ${title(item.comparison?.status || 'unknown')} local observation between the selected views` : `Confidence: ${title(finding.confidence)} · Introduced by this change: ${finding.introduced_by_change.status}`));
    const acceptance=acceptanceBlock(item.id);if(acceptance)host.append(acceptance);
    const evidence = el('div', 'evidence');
    if (item.comparison) evidence.append(el('p','',item.comparison.rationale));
    evidence.append(el('p', '', finding.introduced_by_change.rationale));
    for (const entry of finding.evidence) {
      evidence.append(el('p', 'source-path', entry.reference), el('pre', '', entry.observation));
    }
    evidence.append(el('h3', '', 'Proposed correction'), el('p', '', finding.proposed_correction));
    for (const criterion of finding.acceptance_criteria || []) evidence.append(el('p', '', `${criterion.criterion}: ${criterion.assessment} — ${criterion.rationale}`));
    if (!(finding.acceptance_criteria || []).length) evidence.append(el('p', 'muted', 'Engineering-rule concern; no unmet acceptance criterion was inferred.'));
    host.append(detail('Evidence, attribution & correction', evidence));
    return host;
  }

  function acceptanceBlock(reference) {
    const entries=acceptedFor(reference);if(!entries.length)return null;
    const host=el('div');
    host.append(el('p','muted',`Signer ${decision.signer} explicitly accepted this degradation in attested review ${decision.id}. The finding/unknown state has not been removed or relabelled ready.`));
    for(const {issue,acceptance} of entries) {
      host.append(el('p','source-path',issue.id),el('p','',acceptance.rationale));
      for(const evidence of acceptance.evidence)host.append(el('p','source-path',evidence));
      if(acceptance.follow_up)host.append(el('p','','Follow-up: '+acceptance.follow_up));
    }
    return detail('Attested accepted degradation — risk remains',host);
  }

  function metricTable(region) {
    const host = el('section', 'metrics-block');
    const own = region.metrics.length ? region.metrics : region.context_metrics;
    if (!own.length) return host;
    host.append(el('h3', '', region.metrics.length ? 'Region measurements' : 'Enclosing function measurements'));
    const table = el('table');
    const head = el('thead'), row = el('tr');
    for (const name of viewSnapshot ? ['Metric card', 'Snapshot value'] : ['Metric card', 'Before', 'After', 'Change']) { const cell = el('th', '', name); cell.scope = 'col'; row.append(cell); }
    head.append(row); table.append(head);
    let body = el('tbody');
    const nodes = own.map(id => byId.get(id)).filter(Boolean).sort((left, right) =>
      left.properties.observation.subject.localeCompare(right.properties.observation.subject) || metricId(left).localeCompare(metricId(right)));
    const subjects = new Set(nodes.map(node => node.properties.observation.subject));
    let previousSubject = null;
    for (const node of nodes) {
      if (subjects.size > 1 && node.properties.observation.subject !== previousSubject) {
        if (body.childElementCount) table.append(body);
        body = el('tbody');
        const group = el('tr'), heading = el('th', '', node.properties.observation.subject);
        heading.colSpan = viewSnapshot ? 2 : 4; heading.scope = 'rowgroup'; group.append(heading); body.append(group);
        previousSubject = node.properties.observation.subject;
      }
      const metric = metricId(node), observation = node.properties.observation;
      const row = el('tr'), label = el('td');
      label.append(cardCallout(metric, metricCards.get(metric)?.title || metric));
      row.append(label);
      for (const side of viewSnapshot ? ['after'] : ['before', 'after']) {
        const sample = observation[side], cell = el('td', 'metric-value');
        cell.append(el('span', '', describeValue(sample)));
        if (sample.reason) cell.append(detail('Reason', el('p', 'unknown-text', sample.reason)));
        row.append(cell);
      }
      if (!viewSnapshot) row.append(el('td', '', changeText(node)));
      body.append(row);
    }
    table.append(body); host.append(table);
    return host;
  }

  function counterpart(region, side) {
    if (side === region.side) return { start: region.start_line, end: region.end_line, note: region.start_line ? 'Selected recorded region' : 'File-level context; no source range was reported' };
    if (viewComparison) {
      for (const item of regionFindings(region)) {
        const location=item.comparison?.[side]?.[0];
        if (location) return {start:location.start_line,end:location.end_line,note:'Matched local observation in the other recorded view'};
      }
    }
    for (const id of [...region.metrics, ...region.context_metrics]) {
      const node = byId.get(id), value = node?.properties.observation;
      const location = node?.properties[side + '_location'];
      if (location && value.before.status === 'measured' && value.after.status === 'measured') {
        return { start: location.start_line, end: location.end_line, note: region.metrics.length ? 'Matched recorded subject' : 'Matched enclosing function; not an exact branch mapping' };
      }
    }
    for (const impact of region.impact) {
      if (impact.kind === 'changed_function' && impact.function[side]) {
        return { start: impact.function[side].start_line, end: impact.function[side].end_line, note: 'Matched function from recorded impact analysis' };
      }
    }
    return { start: null, end: null, note: 'Opposite revision; no reliable matching region was established' };
  }

  function splitSourceLines(text) {
    if (!text) return [];
    return text.endsWith('\n') ? text.slice(0, -1).split('\n') : text.split('\n');
  }

  function myersDiff(oldLines, newLines) {
    const n = oldLines.length, m = newLines.length;
    let prefix = 0;
    while (prefix < n && prefix < m && oldLines[prefix] === newLines[prefix]) prefix++;
    let suffix = 0;
    while (suffix < n - prefix && suffix < m - prefix && oldLines[n - 1 - suffix] === newLines[m - 1 - suffix]) suffix++;
    const a = oldLines.slice(prefix, n - suffix);
    const b = newLines.slice(prefix, m - suffix);
    const ops = [];
    for (let i = 0; i < prefix; i++) ops.push({ type: 'ctx', oldLine: i + 1, newLine: i + 1, text: oldLines[i] });
    const na = a.length, nb = b.length;
    if (na === 0 && nb === 0) {
      // identical
    } else if (na === 0) {
      for (let j = 0; j < nb; j++) ops.push({ type: 'add', oldLine: null, newLine: prefix + j + 1, text: b[j] });
    } else if (nb === 0) {
      for (let i = 0; i < na; i++) ops.push({ type: 'del', oldLine: prefix + i + 1, newLine: null, text: a[i] });
    } else {
      const maxD = Math.min(na + nb, 1500);
      const offset = maxD;
      const v = new Int32Array(2 * maxD + 1);
      const trace = [];
      let foundD = -1;
      for (let d = 0; d <= maxD; d++) {
        trace.push(v.slice());
        for (let k = -d; k <= d; k += 2) {
          let x;
          if (k === -d || (k !== d && v[k - 1 + offset] < v[k + 1 + offset])) {
            x = v[k + 1 + offset];
          } else {
            x = v[k - 1 + offset] + 1;
          }
          let y = x - k;
          while (x < na && y < nb && a[x] === b[y]) { x++; y++; }
          v[k + offset] = x;
          if (x >= na && y >= nb) { foundD = d; break; }
        }
        if (foundD >= 0) break;
      }
      if (foundD < 0) {
        for (let i = 0; i < na; i++) ops.push({ type: 'del', oldLine: prefix + i + 1, newLine: null, text: a[i] });
        for (let j = 0; j < nb; j++) ops.push({ type: 'add', oldLine: null, newLine: prefix + j + 1, text: b[j] });
      } else {
        const middle = [];
        let x = na, y = nb;
        for (let d = foundD; d > 0; d--) {
          const prev = trace[d];
          const k = x - y;
          let prevK;
          if (k === -d || (k !== d && prev[k - 1 + offset] < prev[k + 1 + offset])) {
            prevK = k + 1;
          } else {
            prevK = k - 1;
          }
          const prevX = prev[prevK + offset];
          const prevY = prevX - prevK;
          while (x > prevX && y > prevY) {
            middle.push({ type: 'ctx', oldLine: prefix + x, newLine: prefix + y, text: a[x - 1] });
            x--; y--;
          }
          if (x === prevX) {
            middle.push({ type: 'add', oldLine: null, newLine: prefix + y, text: b[y - 1] });
            y--;
          } else {
            middle.push({ type: 'del', oldLine: prefix + x, newLine: null, text: a[x - 1] });
            x--;
          }
        }
        while (x > 0 && y > 0) {
          middle.push({ type: 'ctx', oldLine: prefix + x, newLine: prefix + y, text: a[x - 1] });
          x--; y--;
        }
        for (let i = middle.length - 1; i >= 0; i--) ops.push(middle[i]);
      }
    }
    for (let i = 0; i < suffix; i++) {
      ops.push({ type: 'ctx', oldLine: n - suffix + i + 1, newLine: m - suffix + i + 1, text: oldLines[n - suffix + i] });
    }
    return ops;
  }

  function buildHunksFromOps(ops, context = 3, focus = null) {
    const keep = new Array(ops.length).fill(false);
    for (let i = 0; i < ops.length; i++) {
      const op = ops[i];
      const isChange = op.type !== 'ctx';
      const inFocus = focus?.startLine && (
        focus.side === 'before'
          ? (op.oldLine !== null && op.oldLine >= focus.startLine && op.oldLine <= (focus.endLine || focus.startLine))
          : (op.newLine !== null && op.newLine >= focus.startLine && op.newLine <= (focus.endLine || focus.startLine))
      );
      if (isChange || inFocus) {
        const lo = Math.max(0, i - context);
        const hi = Math.min(ops.length - 1, i + context);
        for (let k = lo; k <= hi; k++) keep[k] = true;
      }
    }
    const hunks = [];
    let i = 0;
    while (i < ops.length) {
      if (!keep[i]) { i++; continue; }
      const start = i;
      while (i < ops.length && keep[i]) i++;
      const slice = ops.slice(start, i);
      const firstOld = slice.find(o => o.oldLine !== null)?.oldLine || 0;
      const firstNew = slice.find(o => o.newLine !== null)?.newLine || 0;
      const oldCount = slice.filter(o => o.oldLine !== null).length;
      const newCount = slice.filter(o => o.newLine !== null).length;
      hunks.push({
        header: `@@ -${firstOld},${oldCount} +${firstNew},${newCount} @@`,
        lines: slice
      });
    }
    return hunks;
  }

  function extractUnifiedDiffForPath(rawDiff, path) {
    if (!rawDiff) return null;
    const clean = rawDiff.replace(/\x1b\[[0-9;]*m/g, '');
    const lines = clean.split('\n');
    const normalizePath = raw => raw.replace(/^[ab]\//, '').replace(/\t.*$/, '').trim();
    let inFile = false;
    const hunks = [];
    let current = null;
    let oldLine = 0, newLine = 0, added = 0, removed = 0;
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i];
      if (line.startsWith('diff --git ') || line.startsWith('--- ')) {
        if (line.startsWith('diff --git ')) { inFile = false; current = null; continue; }
        const next = lines[i + 1] || '';
        if (next.startsWith('+++ ')) {
          const oldPath = normalizePath(line.slice(4));
          const newPath = normalizePath(next.slice(4));
          inFile = oldPath === path || newPath === path;
          current = null;
          i++;
          continue;
        }
      }
      if (!inFile) continue;
      if (line.startsWith('@@ ')) {
        const m = line.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/);
        oldLine = m ? Number(m[1]) : 1;
        newLine = m ? Number(m[2]) : 1;
        current = { header: line, lines: [] };
        hunks.push(current);
      } else if (current) {
        if (line.startsWith('+') && !line.startsWith('+++')) {
          added++;
          current.lines.push({ type: 'add', oldLine: null, newLine: newLine++, text: line.slice(1) });
        } else if (line.startsWith('-') && !line.startsWith('---')) {
          removed++;
          current.lines.push({ type: 'del', oldLine: oldLine++, newLine: null, text: line.slice(1) });
        } else if (line.startsWith(' ')) {
          current.lines.push({ type: 'ctx', oldLine: oldLine++, newLine: newLine++, text: line.slice(1) });
        }
      }
    }
    if (!hunks.length) return null;
    return { kind: 'recorded_diff', added, removed, ops: null, hunks };
  }

  function getFileDiff(entry) {
    if (entry.diffCache !== undefined) return entry.diffCache;
    if (viewSnapshot) {
      entry.diffCache = { kind: 'snapshot', added: 0, removed: 0, ops: null, hunks: [] };
      return entry.diffCache;
    }
    const snapshot = snapshots.get(entry.change + '\0' + entry.path);
    const before = snapshot?.before;
    const after = snapshot?.after;
    if (before?.status === 'absent' && after?.status === 'present') {
      const afterLines = splitSourceLines(after.text);
      const ops = afterLines.map((text, idx) => ({ type: 'add', oldLine: null, newLine: idx + 1, text }));
      entry.diffCache = { kind: 'added', added: ops.length, removed: 0, ops, hunks: buildHunksFromOps(ops, 3) };
      return entry.diffCache;
    }
    if (before?.status === 'present' && after?.status === 'absent') {
      const beforeLines = splitSourceLines(before.text);
      const ops = beforeLines.map((text, idx) => ({ type: 'del', oldLine: idx + 1, newLine: null, text }));
      entry.diffCache = { kind: 'deleted', added: 0, removed: ops.length, ops, hunks: buildHunksFromOps(ops, 3) };
      return entry.diffCache;
    }
    if (before?.status === 'present' && after?.status === 'present') {
      if (before.text === after.text) {
        entry.diffCache = { kind: 'unchanged', added: 0, removed: 0, ops: [], hunks: [] };
        return entry.diffCache;
      }
      const oldLines = splitSourceLines(before.text);
      const newLines = splitSourceLines(after.text);
      const ops = myersDiff(oldLines, newLines);
      let added = 0, removed = 0;
      for (const op of ops) {
        if (op.type === 'add') added++;
        else if (op.type === 'del') removed++;
      }
      entry.diffCache = { kind: 'modified', added, removed, ops, hunks: buildHunksFromOps(ops, 3) };
      return entry.diffCache;
    }
    const change = changes.get(entry.change);
    const parsed = extractUnifiedDiffForPath(change?.diff, entry.path);
    if (parsed) {
      entry.diffCache = parsed;
      return entry.diffCache;
    }
    entry.diffCache = {
      kind: 'unavailable',
      added: 0,
      removed: 0,
      ops: null,
      hunks: [],
      reason: after?.reason || before?.reason || change?.diff_status || 'Recorded file diff unavailable.'
    };
    return entry.diffCache;
  }

  function scrollCodeToHighlight(codeEl) {
    requestAnimationFrame(() => {
      const target = codeEl.querySelector('.highlight');
      if (!target) return;
      codeEl.scrollTop = Math.max(0, target.offsetTop - codeEl.offsetTop - Math.floor(codeEl.clientHeight / 3));
    });
  }

  function subjectShortLabel(subject) {
    const idx = subject.indexOf('#');
    if (idx < 0) return subject;
    let local = subject.slice(idx + 1);
    if (local.startsWith('function:')) local = local.slice(9);
    else if (local.startsWith('class:')) local = local.slice(6);
    return local.replace(/:\d+$/, '');
  }

  function buildFileMetricScopes(entry) {
    const nodes = entry.metrics.map(id => byId.get(id)).filter(Boolean);
    const fileNodes = [];
    const bySubject = new Map();
    for (const node of nodes) {
      const scope = node.properties.scope;
      const subject = node.properties.observation.subject || entry.path;
      if (scope === 'file') {
        fileNodes.push(node);
        continue;
      }
      if (/#<(Function|Class|File)>$/.test(subject)) continue;
      if (!bySubject.has(subject)) {
        const afterLoc = node.properties.after_location;
        const beforeLoc = node.properties.before_location;
        const loc = afterLoc || beforeLoc || null;
        const side = afterLoc ? 'after' : 'before';
        const matchReg = loc
          ? entry.regions.find(r => r.side === side && r.start_line === loc.start_line && r.end_line === loc.end_line)
            || entry.regions.find(r => r.metrics.includes(node.id))
          : entry.regions.find(r => r.metrics.includes(node.id));
        bySubject.set(subject, {
          key: subject,
          scope,
          label: subjectShortLabel(subject),
          startLine: loc?.start_line || null,
          endLine: loc?.end_line || loc?.start_line || null,
          side,
          regionId: matchReg?.id || null,
          nodes: []
        });
      }
      bySubject.get(subject).nodes.push(node);
    }

    const shortMetric = m => ({
      method_length: 'lines',
      parameter_count: 'params',
      nesting_depth: 'nesting',
      cyclomatic_complexity: 'complexity',
      class_length: 'lines',
      method_count: 'methods',
      class_complexity: 'complexity'
    }[m] || m.replaceAll('_', ' '));

    const subjects = Array.from(bySubject.values()).map(sub => {
      sub.nodes.sort((a, b) => metricId(a).localeCompare(metricId(b)));
      let growthScore = 0;
      let changedCount = 0;
      let isNew = false;
      let isRemoved = false;
      const deltaParts = [];
      const values = {};
      for (const n of sub.nodes) {
        const obs = n.properties.observation;
        const d = n.properties.delta;
        const name = shortMetric(obs.metric);
        values[obs.metric] = {
          before: obs.before.status === 'measured' ? obs.before.value : null,
          after: obs.after.status === 'measured' ? obs.after.value : null,
          delta: typeof d === 'number' ? d : null,
          node: n
        };
        if (typeof d === 'number' && d !== 0) {
          changedCount++;
          if (d > 0) growthScore += d;
          deltaParts.push(`${d > 0 ? '+' : ''}${d} ${name}`);
        } else if (isAbsent(obs.before) && obs.after.status === 'measured') {
          changedCount++;
          isNew = true;
        } else if (isAbsent(obs.after) && obs.before.status === 'measured') {
          changedCount++;
          isRemoved = true;
        }
      }
      sub.values = values;
      sub.isAnonymous = sub.label.includes('<anonymous@');
      sub.growthScore = growthScore;
      sub.changedCount = changedCount;
      sub.deltaSummary = deltaParts.length
        ? deltaParts.slice(0, 2).join(', ')
        : isNew ? 'new' : isRemoved ? 'removed' : '';
      return sub;
    });

    // Drop routine anonymous inline callbacks (e.g. 1-line .map/.filter arrows)
    // unless they actually cross a notable complexity/nesting/length/param anomaly threshold.
    const filteredSubjects = subjects.filter(sub => {
      if (!sub.isAnonymous) return true;
      const cc = sub.values.cyclomatic_complexity?.after || 0;
      const nd = sub.values.nesting_depth?.after || 0;
      const len = sub.values.method_length?.after || 0;
      const pc = sub.values.parameter_count?.after || 0;
      return cc > 10 || nd >= 4 || len >= 40 || pc >= 6;
    });

    filteredSubjects.sort((a, b) =>
      b.growthScore - a.growthScore
      || b.changedCount - a.changedCount
      || (a.startLine || 0) - (b.startLine || 0)
      || a.label.localeCompare(b.label)
    );
    fileNodes.sort((a, b) => metricId(a).localeCompare(metricId(b)));
    return { fileNodes, subjects: filteredSubjects };
  }

  function detectFileAnomalies(entry) {
    const { fileNodes, subjects } = buildFileMetricScopes(entry);
    const anomalies = [];

    for (const n of fileNodes) {
      const obs = n.properties.observation;
      const id = metricId(n);
      const after = obs.after.status === 'measured' ? obs.after.value : null;
      const d = typeof n.properties.delta === 'number' ? n.properties.delta : null;
      const isNew = !viewSnapshot && isAbsent(obs.before) && after !== null;
      if (obs.metric === 'duplicated_tokens' && after !== null && after > 0) {
        anomalies.push({
          rank: after >= 80 ? 0 : 1,
          tone: after >= 80 ? 'high' : 'medium',
          badge: 'Duplication',
          metricId: id,
          summary: `${after} duplicated tokens in changed code`,
          why: 'Repeated token windows often indicate copy-pasted helpers instead of reusing existing utilities.',
          subject: null
        });
      } else if (obs.metric === 'public_surface' && after !== null && ((d !== null && d >= 5) || (isNew && after >= 15))) {
        anomalies.push({
          rank: 3,
          tone: 'medium',
          badge: 'API sprawl',
          metricId: id,
          summary: d !== null && d >= 5 ? `Public surface grew by +${d} (now ${after} exports)` : `Large public surface: ${after} exported bindings`,
          why: 'Wide exported surfaces enlarge the compatibility contract. Verify internal helpers are not unnecessarily exported.',
          subject: null
        });
      } else if (obs.metric === 'dependency_fan_out' && after !== null && ((d !== null && d >= 4) || after >= 15)) {
        anomalies.push({
          rank: 3,
          tone: 'medium',
          badge: 'Coupling',
          metricId: id,
          summary: d !== null && d >= 4 ? `Dependencies grew by +${d} (now ${after})` : `High dependency fan-out: ${after} imports`,
          why: 'Many imports increase change coupling and hallucinated-dependency risk. Confirm every import is needed.',
          subject: null
        });
      }
    }

    for (const sub of subjects) {
      const v = sub.values;
      const cc = v.cyclomatic_complexity;
      if (cc?.after !== null && cc?.after !== undefined && (cc.after > 10 || (cc.delta !== null && cc.delta >= 4))) {
        anomalies.push({
          rank: cc.after >= 15 ? 0 : 1,
          tone: cc.after >= 15 ? 'high' : 'medium',
          badge: 'Complexity',
          metricId: 'metric.cyclomatic-complexity',
          summary: `${sub.label}: cyclomatic complexity ${cc.after}${cc.delta ? ` (${cc.delta > 0 ? '+' : ''}${cc.delta})` : ''}`,
          why: 'High branching concentration (CC > 10) signals complexity erosion or defensive bloat — verify every branch is needed.',
          subject: sub
        });
      }
      const nd = v.nesting_depth;
      if (nd?.after !== null && nd?.after !== undefined && (nd.after >= 4 || (nd.delta !== null && nd.delta >= 2 && nd.after >= 3))) {
        anomalies.push({
          rank: nd.after >= 5 ? 0 : 2,
          tone: nd.after >= 5 ? 'high' : 'medium',
          badge: 'Deep nesting',
          metricId: 'metric.nesting-depth',
          summary: `${sub.label}: nesting depth ${nd.after}${nd.delta ? ` (${nd.delta > 0 ? '+' : ''}${nd.delta})` : ''}`,
          why: 'Deep control-flow nesting obscures unhappy paths and error handling. Consider early returns or flattening.',
          subject: sub
        });
      }
      const len = v.method_length;
      if (len?.after !== null && len?.after !== undefined && (len.after >= 50 || (len.delta !== null && len.delta >= 25))) {
        anomalies.push({
          rank: len.after >= 100 ? 1 : 2,
          tone: len.after >= 100 ? 'high' : 'medium',
          badge: 'Long function',
          metricId: 'metric.method-length',
          summary: `${sub.label}: ${len.after} code lines${len.delta ? ` (${len.delta > 0 ? '+' : ''}${len.delta})` : ''}`,
          why: 'Long function bodies increase review burden and often bundle unrelated responsibilities.',
          subject: sub
        });
      }
      const pc = v.parameter_count;
      if (pc?.after !== null && pc?.after !== undefined && (pc.after >= 6 || (pc.delta !== null && pc.delta >= 3))) {
        anomalies.push({
          rank: 3,
          tone: 'medium',
          badge: 'Wide signature',
          metricId: 'metric.parameter-count',
          summary: `${sub.label}: ${pc.after} parameters${pc.delta ? ` (${pc.delta > 0 ? '+' : ''}${pc.delta})` : ''}`,
          why: 'Many positional parameters make call sites fragile. Confirm all inputs belong together.',
          subject: sub
        });
      }
      const clsCc = v.class_complexity;
      if (clsCc?.after !== null && clsCc?.after !== undefined && clsCc.after >= 30) {
        anomalies.push({
          rank: 2,
          tone: 'medium',
          badge: 'God class',
          metricId: 'metric.class-complexity',
          summary: `${sub.label}: aggregate class complexity ${clsCc.after}`,
          why: 'Cumulative complexity concentrated inside one class makes safe modification harder.',
          subject: sub
        });
      }
    }

    anomalies.sort((a, b) => a.rank - b.rank || a.summary.localeCompare(b.summary));
    return { anomalies, namedCount: subjects.length };
  }

  function renderSlopTriage(entry, relevantFindings, pass) {
    const { anomalies, namedCount } = detectFileAnomalies(entry);
    const panel = el('section', 'slop-triage');
    panel.dataset.viz = 'slop-triage';

    const head = el('div', 'slop-triage-head');
    head.append(el('h3', 'slop-triage-title', 'What stands out in this file'));
    const pills = el('div', 'kpi-strip');
    pills.append(
      el('span', 'kpi-pill ' + (relevantFindings.length ? 'danger' : 'green'), `${relevantFindings.length} anti-slop ${relevantFindings.length === 1 ? 'finding' : 'findings'}`),
      el('span', 'kpi-pill ' + (anomalies.length ? 'amber' : 'green'), `${anomalies.length} ${anomalies.length === 1 ? 'anomaly' : 'anomalies'}`)
    );
    head.append(pills);
    panel.append(head);

    if (!relevantFindings.length && !anomalies.length) {
      const clean = el('div', 'slop-clean');
      clean.append(
        el('strong', '', 'No automated anti-slop findings or metric anomalies'),
        el('span', '', `Checked ${namedCount} named ${namedCount === 1 ? 'callable' : 'callables'} — no swallowed errors, copy-paste clones, complexity erosion (CC > 10), or deep nesting (≥ 4) detected. Still verify domain logic and edge cases.`)
      );
      panel.append(clean);
      return panel;
    }

    if (anomalies.length) {
      const list = el('div', 'anomaly-list');
      for (const a of anomalies.slice(0, 8)) {
        const card = el('article', 'anomaly-card' + (a.tone === 'high' ? ' high' : ''));
        const body = el('div', 'anomaly-body');
        const h = el('div', 'anomaly-head');
        h.append(badge(a.badge, a.tone), el('span', 'anomaly-summary', a.summary));
        body.append(h, el('p', 'anomaly-why', a.why));
        const actions = el('div', 'anomaly-actions');
        if (a.subject?.startLine) {
          actions.append(button(`Jump L${a.subject.startLine}`, () => {
            state.focus = {
              fileKey: entry.key,
              regionId: a.subject.regionId,
              side: a.subject.side,
              startLine: a.subject.startLine,
              endLine: a.subject.endLine,
              label: a.subject.label,
              nodeId: null,
              metricSubject: a.subject.key
            };
            if (pass in rememberedFocus) rememberedFocus[pass] = state.focus;
            render();
          }, 'focus-chip'));
        }
        actions.append(cardCallout(a.metricId, 'Why?'));
        card.append(body, actions);
        list.append(card);
      }
      if (anomalies.length > 8) {
        list.append(el('p', 'viz-caption', `+${anomalies.length - 8} additional anomaly signal(s) — use the Measurements dropdown below to inspect every named method.`));
      }
      panel.append(list);
    }
    return panel;
  }

  function renderMetricCards(nodes) {
    const grid = el('div', 'metric-cards-grid');
    for (const node of nodes) {
      const id = metricId(node);
      const obs = node.properties.observation;
      const d = node.properties.delta;
      const added = !viewSnapshot && isAbsent(obs.before) && obs.after.status === 'measured';
      const removed = !viewSnapshot && isAbsent(obs.after) && obs.before.status === 'measured';
      const toneClass = typeof d === 'number' && d > 0 ? ' grew'
        : (typeof d === 'number' && d < 0) || removed ? ' improved'
        : added ? ' added' : '';
      const card = el('article', 'metric-stat-card' + toneClass);
      card.append(cardCallout(id, metricCards.get(id)?.title || id));
      const row = el('div', 'metric-stat-row');
      if (viewSnapshot) {
        row.append(el('span', 'metric-stat-val', describeValue(obs.after)));
      } else {
        const beforeText = describeValue(obs.before);
        const afterText = describeValue(obs.after);
        row.append(el('span', 'metric-stat-val', `${beforeText} → ${afterText}`));
        if (typeof d === 'number' && d !== 0) {
          row.append(badge((d > 0 ? '+' : '') + d, d > 0 ? 'high' : 'resolved'));
        } else if (added) {
          row.append(badge('New', 'low'));
        } else if (removed) {
          row.append(badge('Removed', 'resolved'));
        } else if (obs.after.status === 'unavailable' || obs.before.status === 'unavailable') {
          row.append(badge('Unavailable', 'medium'));
        }
      }
      card.append(row);
      const reason = obs.after.reason || (!viewSnapshot && obs.before.status === 'unavailable' ? obs.before.reason : null);
      if (reason && (obs.after.status !== 'measured' || obs.before.status === 'unavailable')) {
        card.append(el('span', 'metric-stat-note', reason));
      }
      grid.append(card);
    }
    return grid;
  }

  function fileMetricInspector(entry, activeFocus, pass) {
    if (!entry.metrics.length) return null;
    const { fileNodes, subjects } = buildFileMetricScopes(entry);
    if (!fileNodes.length && !subjects.length) return null;

    // Match dropdown selection to current in-file focus when a method/class is focused;
    // otherwise default to the file-level measurements.
    let selectedKey = '__file__';
    if (activeFocus) {
      const matched = subjects.find(sub =>
        (activeFocus.metricSubject && sub.key === activeFocus.metricSubject)
        || (activeFocus.regionId && sub.regionId === activeFocus.regionId)
        || (activeFocus.startLine && sub.startLine === activeFocus.startLine && sub.endLine === (activeFocus.endLine || activeFocus.startLine))
        || (activeFocus.label && sub.label === activeFocus.label)
      );
      if (matched) selectedKey = matched.key;
    }

    const panel = el('section', 'metric-panel metrics-block');
    panel.dataset.viz = 'file-measurements';
    const head = el('div', 'metric-panel-head');
    const selectId = 'metric-scope-' + entry.path.replace(/[^a-z0-9]/gi, '-');
    const lbl = el('label', '', 'Measurements');
    lbl.htmlFor = selectId;
    const select = el('select', 'metric-scope-select');
    select.id = selectId;

    const fileChanged = fileNodes.filter(n => changed(n)).length;
    const fileOpt = el('option', '', `File overview — ${entry.path.split('/').pop()}${fileChanged ? ` (${fileChanged} changed)` : ''}`);
    fileOpt.value = '__file__';
    select.append(fileOpt);

    for (const sub of subjects) {
      const prefix = sub.scope === 'class' ? 'class' : 'fn';
      const lines = sub.startLine ? ` (L${sub.startLine}${sub.endLine && sub.endLine !== sub.startLine ? '–' + sub.endLine : ''})` : '';
      const delta = sub.deltaSummary ? ` · ${sub.deltaSummary}` : '';
      const opt = el('option', '', `${prefix} ${sub.label}${lines}${delta}`);
      opt.value = sub.key;
      select.append(opt);
    }
    select.value = selectedKey;

    const changedMethods = subjects.filter(s => s.changedCount > 0);
    const summaryText = subjects.length
      ? `${subjects.length} ${subjects.length === 1 ? 'method' : 'methods'}${changedMethods.length ? ` · ${changedMethods.length} changed` : ''}`
      : `${fileNodes.length} file metrics`;

    const applyScope = key => {
      if (key === '__file__') {
        state.focus = null;
        if (pass in rememberedFocus) rememberedFocus[pass] = null;
      } else {
        const sub = subjects.find(s => s.key === key);
        if (sub) {
          state.focus = {
            fileKey: entry.key,
            regionId: sub.regionId,
            side: sub.side,
            startLine: sub.startLine,
            endLine: sub.endLine,
            label: sub.label,
            nodeId: null,
            metricSubject: sub.key
          };
          if (pass in rememberedFocus) rememberedFocus[pass] = state.focus;
        }
      }
      render();
    };
    select.addEventListener('change', () => applyScope(select.value));

    head.append(lbl, select, el('span', 'kpi-pill', summaryText));
    panel.append(head);

    if (selectedKey === '__file__') {
      if (fileNodes.length) {
        panel.append(renderMetricCards(fileNodes));
      } else {
        panel.append(el('p', 'metric-stat-note', 'No file-level metrics recorded. Choose a method above to inspect its measurements.'));
      }
      const hotspots = (changedMethods.length ? changedMethods : subjects).slice(0, 6);
      if (hotspots.length && changedMethods.length) {
        const strip = el('div', 'metric-hotspots');
        strip.append(el('span', '', 'Changed methods:'));
        for (const sub of hotspots) {
          const chip = button(`${sub.label}${sub.deltaSummary ? ' · ' + sub.deltaSummary : ''}`, () => applyScope(sub.key), 'focus-chip');
          strip.append(chip);
        }
        panel.append(strip);
      }
    } else {
      const sub = subjects.find(s => s.key === selectedKey);
      if (sub) {
        panel.append(renderMetricCards(sub.nodes));
      }
    }
    return panel;
  }

  function fileSourceViewer(entry, focus) {
    const host = el('section');
    const toolbar = el('div', 'source-toolbar'), body = el('div'), caption = el('p', 'source-caption');
    const fileDiff = getFileDiff(entry);
    const hasDiff = !viewSnapshot && ['added', 'deleted', 'modified', 'recorded_diff'].includes(fileDiff.kind);
    const focusRegion = focus?.regionId ? regionsById.get(focus.regionId) : null;
    let side = viewSnapshot ? 'after' : (hasDiff && focus?.side !== 'before' ? 'diff' : (focus?.side || 'after'));
    let full = false;
    const before = button(viewComparison ? 'Before: ' + comparisonBefore.view : 'Before', () => { side = 'before'; full = false; update(); });
    const after = button(viewSnapshot ? 'View snapshot' : viewComparison ? 'After: ' + comparisonAfter.view : 'After', () => { side = 'after'; full = false; update(); });
    const diffBtn = button('File diff', () => { side = 'diff'; full = false; update(); });
    const expand = button('Show full file', () => { full = !full; update(); });
    if (viewSnapshot) { before.hidden = true; diffBtn.hidden = true; }
    toolbar.append(before, after, diffBtn, expand);
    host.append(toolbar, body, caption);

    function resolvedRange(targetSide) {
      if (focus?.startLine) {
        if (targetSide === focus.side) {
          return {
            start: focus.startLine,
            end: focus.endLine || focus.startLine,
            note: focus.label ? `Focused: ${focus.label}` : 'Selected recorded range'
          };
        }
        if (focusRegion) return counterpart(focusRegion, targetSide);
      }
      if (focusRegion) return counterpart(focusRegion, targetSide);
      return { start: null, end: null, note: 'Full file view' };
    }

    function update() {
      before.setAttribute('aria-pressed', String(side === 'before'));
      after.setAttribute('aria-pressed', String(side === 'after'));
      diffBtn.setAttribute('aria-pressed', String(side === 'diff'));
      body.replaceChildren();

      if (side === 'diff') {
        if (fileDiff.kind === 'unchanged') {
          expand.hidden = true;
          body.append(el('p', 'empty', 'No textual changes in this file (unchanged recorded context). Switch to After to read the file source.'));
          caption.textContent = `${entry.path} · identical in before and after revisions.`;
          return;
        }
        if (fileDiff.kind === 'unavailable') {
          expand.hidden = true;
          body.append(el('p', 'empty', fileDiff.reason || 'Recorded file diff unavailable.'));
          caption.textContent = `${entry.path} · diff unavailable.`;
          return;
        }
        const canExpand = Array.isArray(fileDiff.ops) && fileDiff.ops.length > 0;
        expand.hidden = !canExpand;
        expand.textContent = full ? 'Show changed hunks' : 'Show full diff';
        const code = el('div', 'source-code');
        code.dataset.view = 'file-diff';
        code.setAttribute('aria-label', `Unified file diff for ${entry.path}`);
        const focusStart = focus?.startLine || null;
        const focusEnd = focus?.endLine || focusStart;
        const focusSide = focus?.side || 'after';
        const isHighlighted = op => {
          if (!focusStart) return false;
          const ln = focusSide === 'before' ? op.oldLine : op.newLine;
          return ln !== null && ln >= focusStart && ln <= focusEnd;
        };
        const appendOp = op => {
          const cls = op.type === 'add' ? 'diff-add' : op.type === 'del' ? 'diff-del' : 'diff-ctx';
          const row = el('div', 'source-line diff-line ' + cls + (isHighlighted(op) ? ' highlight' : ''));
          const oldNum = el('span', 'diff-num', op.oldLine === null ? '' : op.oldLine); oldNum.setAttribute('aria-hidden', 'true');
          const newNum = el('span', 'diff-num', op.newLine === null ? '' : op.newLine); newNum.setAttribute('aria-hidden', 'true');
          const marker = el('span', 'diff-marker', op.type === 'add' ? '+' : op.type === 'del' ? '−' : ' '); marker.setAttribute('aria-hidden', 'true');
          row.append(oldNum, newNum, marker, el('span', 'line-text', op.text || ' '));
          code.append(row);
        };
        if (full && canExpand) {
          for (const op of fileDiff.ops) appendOp(op);
        } else {
          const hunks = canExpand ? buildHunksFromOps(fileDiff.ops, 3, focus) : fileDiff.hunks;
          for (const hunk of hunks) {
            const hRow = el('div', 'source-line diff-line diff-hunk');
            const m = el('span', 'diff-marker', '@@'); m.setAttribute('aria-hidden', 'true');
            hRow.append(el('span', 'diff-num', ''), el('span', 'diff-num', ''), m, el('span', 'line-text', hunk.header));
            code.append(hRow);
            for (const op of hunk.lines) appendOp(op);
          }
        }
        body.append(code);
        const kindLabel = fileDiff.kind === 'added' ? 'New file' : fileDiff.kind === 'deleted' ? 'Deleted file' : fileDiff.kind === 'recorded_diff' ? 'Recorded change diff' : 'Modified file';
        caption.textContent = `${kindLabel}: +${fileDiff.added} / −${fileDiff.removed} lines in ${entry.path}.${focus?.label ? ` Highlighting ${focus.label} (lines ${focusStart}–${focusEnd}).` : ''}`;
        scrollCodeToHighlight(code);
        return;
      }

      const snapshot = snapshots.get(entry.change + '\0' + entry.path);
      const source = snapshot?.[side];
      if (!source || source.status !== 'present') {
        body.append(el('p', 'empty', source?.status === 'absent' ? 'This file is absent in this recorded revision.' : source?.reason || 'Recorded source was not exported. No working-copy bytes are substituted.'));
        expand.hidden = true;
        caption.textContent = viewComparison ? `${side==='before'?'Before':'After'} view ${(side==='before'?comparisonBefore:comparisonAfter).view}` : viewSnapshot ? `Recorded view ${viewSnapshot.view} @ ${viewSnapshot.state}` : `${side} snapshot · change ${entry.change}`;
        return;
      }
      const range = resolvedRange(side);
      const lines = source.text.split('\n');
      const start = full || !range.start ? 1 : Math.max(1, range.start - 8);
      const end = full ? lines.length : Math.min(lines.length, range.start ? Math.max(start + 35, Math.min((range.end || start) + 8, start + 399)) : Math.min(lines.length, 400));
      const code = el('div', 'source-code');
      code.setAttribute('aria-label', `${side} recorded source, lines ${start} through ${end}`);
      for (let i = start; i <= end; i++) {
        const line = el('div', 'source-line' + (range.start && i >= range.start && i <= range.end ? ' highlight' : ''));
        const number = el('span', 'line-number', i); number.setAttribute('aria-hidden', 'true');
        line.append(number, el('span', 'line-text', lines[i - 1] || ' ')); code.append(line);
      }
      body.append(code);
      expand.hidden = lines.length <= (end - start + 1) && !full;
      expand.textContent = full ? 'Show focused context' : 'Show full file';
      const compared = comparedFiles.get(entry.change), pin = side === 'before' ? comparisonBefore : comparisonAfter;
      caption.textContent = viewComparison ? `${side==='before'?'Before':'After'} ${pin.view}: ${compared?.[side+'_path'] || entry.path}, lines ${start}–${end} of ${lines.length}. State ${pin.state}. ${range.note}.` : viewSnapshot ? `Recorded view ${viewSnapshot.view}: lines ${start}–${end} of ${lines.length}. State ${viewSnapshot.state}. No working-copy bytes or before revision.` : `Recorded ${side}: lines ${start}–${end} of ${lines.length}. ${range.note}. ${snapshot.reviewed_root ? 'Selected source file.' : 'Caller context only, not an additional reviewed root.'}`;
      scrollCodeToHighlight(code);
    }
    update();
    return host;
  }

  function sourceViewer(region) {
    const entry = fileEntryByKey.get(fileKeyOf(region.path, region.change));
    if (entry) {
      return fileSourceViewer(entry, {
        fileKey: entry.key,
        regionId: region.id,
        side: region.side,
        startLine: region.start_line || null,
        endLine: region.end_line || region.start_line || null,
        label: regionName(region),
        nodeId: null
      });
    }
    return el('p', 'empty', 'Recorded source unavailable.');
  }

  function renderFileSelection(entry, pass) {
    const host = el('div');
    const compared = comparedFiles.get(entry.change);
    const fileDiff = getFileDiff(entry);
    const statText = ['added', 'deleted', 'modified', 'recorded_diff'].includes(fileDiff.kind)
      ? ` · +${fileDiff.added} / −${fileDiff.removed}`
      : fileDiff.kind === 'unchanged' ? ' · unchanged context' : '';
    const scopeMeta = viewComparison
      ? `${viewComparison.from.view} → ${viewComparison.to.view}${compared ? ' · ' + title(compared.status) : ''}`
      : viewSnapshot ? 'view ' + viewSnapshot.view : 'change ' + entry.change.slice(0, 12);
    host.append(
      el('h2', 'source-path', entry.path),
      el('p', 'region-meta', `${scopeMeta}${statText}`)
    );

    const activeFocus = state.focus && state.focus.fileKey === entry.key ? state.focus : null;
    const relevant = entry.findings
      .map(n => findings.get(n))
      .filter(Boolean)
      .filter(finding => inPass(finding, pass) && (pass !== 'slop' || lifecycleMatches(finding)));

    if (pass === 'slop') {
      host.append(renderSlopTriage(entry, relevant, pass));
    }

    const metricPanel = fileMetricInspector(entry, activeFocus, pass);
    if (metricPanel) host.append(metricPanel);

    if (activeFocus?.startLine) {
      const bar = el('div', 'focus-bar');
      bar.dataset.focus = activeFocus.nodeId || activeFocus.regionId || `${activeFocus.startLine}-${activeFocus.endLine}`;
      bar.append(
        el('span', 'focus-label', `Focused: ${activeFocus.label || 'selected range'}`),
        el('span', 'muted', `Lines ${activeFocus.startLine}–${activeFocus.endLine || activeFocus.startLine} (${viewSnapshot ? 'snapshot' : activeFocus.side})`),
        button('Clear focus', () => { state.focus = null; if (pass in rememberedFocus) rememberedFocus[pass] = null; render(); })
      );
      host.append(bar);
    }

    // On Blast Radius, offer compact jump chips when a file has multiple findings/changed functions.
    // On Anti-slop, anomalies & the Measurements dropdown replace the wall of unlabeled function chips.
    const jumpTargets = [];
    const seenJumps = new Set();
    if (pass === 'risk') {
      for (const item of relevant) {
        const loc = item.finding.locations.find(l => l.path === entry.path) || item.finding.locations[0];
        if (!loc) continue;
        const side = loc.side === 'before' ? 'before' : 'after';
        const matchingRegion = entry.regions.find(r => r.findings.includes(item.number));
        const key = `f:${item.number}`;
        if (seenJumps.has(key)) continue;
        seenJumps.add(key);
        jumpTargets.push({
          label: `F${item.number} · L${loc.start_line}`,
          focus: {
            fileKey: entry.key,
            regionId: matchingRegion?.id || null,
            side,
            startLine: loc.start_line,
            endLine: loc.end_line || loc.start_line,
            label: `F${item.number}: ${item.finding.summary}`,
            nodeId: null
          }
        });
      }
      for (const { item, region } of entry.impact) {
        if (item.kind === 'changed_function') {
          const loc = item.function.after || item.function.before;
          if (!loc) continue;
          const side = item.function.after ? 'after' : 'before';
          const shortName = item.function.id.split('#').pop() || item.function.id;
          const key = `fn:${item.function.id}`;
          if (seenJumps.has(key)) continue;
          seenJumps.add(key);
          jumpTargets.push({
            label: `${shortName} · L${loc.start_line}`,
            focus: {
              fileKey: entry.key,
              regionId: region.id,
              side,
              startLine: loc.start_line,
              endLine: loc.end_line || loc.start_line,
              label: shortName,
              nodeId: item.function.id
            }
          });
        }
      }
    }
    if (jumpTargets.length > 1 && jumpTargets.length <= 10) {
      const jumpStrip = el('div', 'focus-jumps');
      for (const target of jumpTargets) {
        const isCurrent = activeFocus && (
          (target.focus.nodeId && activeFocus.nodeId === target.focus.nodeId) ||
          (target.focus.startLine === activeFocus.startLine && target.focus.endLine === activeFocus.endLine && target.focus.label === activeFocus.label)
        );
        const chip = button(target.label, () => {
          state.focus = target.focus;
          if (pass in rememberedFocus) rememberedFocus[pass] = target.focus;
          render();
        }, 'focus-chip');
        chip.setAttribute('aria-pressed', String(Boolean(isCurrent)));
        jumpStrip.append(chip);
      }
      host.append(jumpStrip);
    }

    for (const finding of relevant) {
      const block = findingBlock(finding.number);
      const loc = finding.finding.locations.find(l => l.path === entry.path);
      if (loc) {
        const matchingRegion = entry.regions.find(r => r.findings.includes(finding.number));
        const callouts = block.querySelector('.callouts');
        if (callouts) {
          callouts.append(button(`Locate L${loc.start_line}–${loc.end_line || loc.start_line}`, () => {
            state.focus = {
              fileKey: entry.key,
              regionId: matchingRegion?.id || null,
              side: loc.side === 'before' ? 'before' : 'after',
              startLine: loc.start_line,
              endLine: loc.end_line || loc.start_line,
              label: `F${finding.number}: ${finding.finding.summary}`,
              nodeId: null
            };
            if (pass in rememberedFocus) rememberedFocus[pass] = state.focus;
            render();
          }, 'card-callout'));
        }
      }
      host.append(block);
    }

    host.append(fileSourceViewer(entry, activeFocus));

    if (pass === 'risk' && entry.impact.length) {
      const impactHost = el('section');
      for (const { item, region } of entry.impact) {
        const row = el('article', 'impact-reference');
        if (item.kind === 'changed_function') {
          const loc = item.function.after || item.function.before;
          const shortName = item.function.id.split('#').pop() || item.function.id;
          row.append(el('h3', '', title(item.function.change) + ' function'), el('code', '', item.function.id));
          row.append(el('p', '', item.function.signature_changed ? 'Declared signature changed.' : 'No declared signature change recorded.'));
          if (loc) {
            row.append(button(`Highlight lines ${loc.start_line}–${loc.end_line}`, () => {
              state.focus = {
                fileKey: entry.key,
                regionId: region.id,
                side: item.function.after ? 'after' : 'before',
                startLine: loc.start_line,
                endLine: loc.end_line || loc.start_line,
                label: shortName,
                nodeId: item.function.id
              };
              rememberedFocus.risk = state.focus;
              render();
            }, 'focus-chip'));
          }
        } else {
          const call = item.call;
          row.append(el('h3', '', title(item.kind)), el('code', '', call.caller + ' → ' + call.callee));
          const binding = call.target_present ? (call.visibility_compatible ? 'Bound direct source reference' : 'Access-incompatible reference') : 'Reference to a removed target';
          row.append(el('p', '', `${binding}. ${call.binding}.`));
          row.append(el('p', 'muted', `${call.location.path}:${call.location.start_line} · declaration ${call.declaration.path}:${call.declaration.start_line}`));
          if (call.configuration_dependent) row.append(el('p', 'muted', 'Configuration-dependent source evidence; active compiler configuration is not established.'));
          row.append(button(`Highlight call at line ${call.location.start_line}`, () => {
            state.focus = {
              fileKey: entry.key,
              regionId: region.id,
              side: region.side,
              startLine: call.location.start_line,
              endLine: call.location.end_line || call.location.start_line,
              label: `${call.caller.split('#').pop()} → ${call.callee.split('#').pop()}`,
              nodeId: call.caller
            };
            rememberedFocus.risk = state.focus;
            render();
          }, 'focus-chip'));
        }
        impactHost.append(row);
      }
      host.append(detail(`Blast radius impact in this file (${entry.impact.length})`, impactHost));
    }

    if (relevant.length) showCard(relevant[0].finding.requirement_or_rule.id);
    return host;
  }

  function lifecycleMatches(item) {
    if (!viewComparison || !['new','existing','resolved','uncertain'].includes(state.filter)) return true;
    return state.filter === 'uncertain' ? ['changed','unknown'].includes(item.comparison?.status) : item.comparison?.status === state.filter;
  }
  function fileEligible(entry) {
    if (state.pass === 'risk') return entry.impact.length > 0 || entry.findings.some(n => { const f = findings.get(n); return f && inPass(f, 'risk'); });
    if (viewComparison && ['new','existing','resolved','uncertain'].includes(state.filter)) return entry.findings.some(n => { const f = findings.get(n); return f && lifecycleMatches(f); });
    if (state.filter === 'concerns') return entry.findings.some(n => { const f = findings.get(n); return f && inPass(f, 'slop'); }) || detectFileAnomalies(entry).anomalies.length > 0;
    if (state.filter === 'changed') return entry.metrics.some(id => changed(byId.get(id)));
    return entry.metrics.length > 0 || entry.findings.length > 0 || entry.regions.length > 0;
  }
  function fileMatches(entry) {
    if (!state.query) return true;
    const metrics = entry.metrics.map(id => byId.get(id)).filter(Boolean).map(node => metricId(node) + ' ' + (metricCards.get(metricId(node))?.title || ''));
    const fItems = entry.findings.map(n => findings.get(n)).filter(Boolean);
    const text = [
      entry.path,
      ...entry.subjects,
      ...metrics,
      entry.findings.map(n => 'F' + n).join(' '),
      ...fItems.map(item => item.finding.summary + ' ' + item.finding.requirement_or_rule.id),
      ...entry.impact.map(({ item }) => item.function?.id || (item.call.caller + ' ' + item.call.callee))
    ].join(' ').toLowerCase();
    return text.includes(state.query.toLowerCase());
  }
  function renderNavigation() {
    const host = $('files'); host.replaceChildren();
    if (state.pass === 'conformance') {
      $('navigation-title').textContent = viewConformance?.scope ? 'View intents' : 'Intents and criteria';
      const query=state.query.toLowerCase();
      const groups=Array.from(intentCatalog.values()).map(intent=>{
        const ownMatch=!query || [intent.id,intent.human_key,intent.title,intent.status,intent.view].join(' ').toLowerCase().includes(query);
        const criteria=intent.criteria.filter(item=>ownMatch || (item.text+' '+item.id+' '+item.navigation_findings.map(number=>'F'+number).join(' ')).toLowerCase().includes(query));
        return {...intent,criteria,visible:ownMatch || criteria.length>0};
      }).filter(intent=>intent.visible).sort((a,b)=>Number(b.scoped)-Number(a.scoped) || a.human_key.localeCompare(b.human_key,undefined,{numeric:true}));
      const selected=groups.find(intent=>intent.id===state.intent) || groups.find(intent=>intent.criteria.some(item=>item.id===state.criterion)) || groups[0];
      state.intent=selected?.id || null;
      if(!selected?.criteria.some(item=>item.id===state.criterion))state.criterion=selected?.criteria[0]?.id || null;
      let contextHeading=false;
      for (const intent of groups) {
        if(viewConformance?.scope && !intent.scoped && !contextHeading) {host.append(el('h3','file-title','Change-linked context (not view assignment)'));contextHeading=true;}
        const group=el('section','intent-group');group.dataset.intentGroup=intent.id;
        const own=button('',()=>{state.intent=intent.id;state.criterion=intent.criteria[0]?.id || null;state.criterionRegion=null;closeMobileFiles();render();},'region-button intent-button');
        own.dataset.intent=intent.id;own.dataset.active=String(intent.id===state.intent);
        own.setAttribute('aria-current',String(intent.id===state.intent && !state.criterion));
        own.append(el('strong','',intent.human_key),el('span','intent-name',intent.title),el('small','',`${intent.status || 'recorded context'} · ${intent.criteria.length} criteria${intent.scoped?' · view '+intent.view:' · change-linked only'}`));
        group.append(own);
        const children=el('div','intent-criteria');
        for (const item of intent.criteria) {
          const control = button('', () => { state.intent=intent.id;state.criterion = item.id; state.criterionRegion = null; closeMobileFiles(); render(); }, 'region-button criterion-button');
          control.dataset.criterion=item.id;
          control.setAttribute('aria-current', String(item.id === state.criterion));
          control.append(el('strong', '', item.text), el('small', '', `Review: ${item.review_assessment} · ${item.navigation_findings.length} related findings`));
          children.append(control);
        }
        group.append(children);host.append(group);
      }
      if (!groups.length) host.append(el('p', 'empty', intentCatalog.size ? 'No intents or criteria match this search.' : viewConformance?.scope ? 'No intents scoped to view '+viewConformance.scope.view+'.' : 'No governing intents resolved.'));
      const criteria=groups.reduce((count,intent)=>count+intent.criteria.length,0);
      $('result-count').textContent = `${groups.length} intents · ${criteria} criteria`;
      return;
    }
    $('navigation-title').textContent = 'Files';
    const visible = fileEntries.filter(entry => fileEligible(entry) && fileMatches(entry));
    if (!visible.some(entry => entry.key === state.file)) {
      const next = visible.find(entry => entry.findings.length > 0) || visible[0] || null;
      state.file = next?.key || null;
      if (!state.file || state.focus?.fileKey !== state.file) state.focus = null;
    }
    const multiRoot = report.selected_roots.length > 1;
    for (const entry of visible) {
      const compared = comparedFiles.get(entry.change);
      const label = compared
        ? (compared.before_path && compared.after_path && compared.before_path !== compared.after_path
          ? `${compared.before_path} → ${compared.after_path}`
          : entry.path)
        : entry.path + (multiRoot ? ' · ' + entry.change.slice(0, 8) : '');
      const control = button('', () => {
        state.file = entry.key;
        state.focus = null;
        if (state.pass in rememberedFiles) {
          rememberedFiles[state.pass] = entry.key;
          rememberedFocus[state.pass] = null;
        }
        closeMobileFiles();
        render();
      }, 'region-button file-button');
      control.dataset.file = entry.key;
      control.dataset.path = entry.path;
      control.setAttribute('aria-current', String(entry.key === state.file));
      const sub = el('small');
      const parts = [];
      const passFindings = entry.findings.filter(n => {
        const f = findings.get(n);
        return f && inPass(f, state.pass) && (state.pass !== 'slop' || lifecycleMatches(f));
      });
      if (passFindings.length) parts.push(passFindings.map(n => 'F' + n).join(', '));
      if (state.pass === 'risk') {
        const fnCount = entry.impact.filter(({ item }) => item.kind === 'changed_function').length;
        const callCount = entry.impact.length - fnCount;
        if (fnCount) parts.push(`${fnCount} changed ${fnCount === 1 ? 'fn' : 'fns'}`);
        if (callCount) parts.push(`${callCount} ${callCount === 1 ? 'call' : 'calls'}`);
      } else {
        const { anomalies } = detectFileAnomalies(entry);
        if (anomalies.length) parts.push(`${anomalies.length} ${anomalies.length === 1 ? 'anomaly' : 'anomalies'}`);
        else if (!passFindings.length) parts.push('no slop signals');
      }
      if (compared?.status) parts.push(title(compared.status));
      sub.append(document.createTextNode(parts.join(' · ')));
      const diff = getFileDiff(entry);
      if (['added', 'deleted', 'modified', 'recorded_diff'].includes(diff.kind)) {
        if (parts.length) sub.append(document.createTextNode(' · '));
        sub.append(el('span', 'file-stat-add', `+${diff.added}`), document.createTextNode(' '), el('span', 'file-stat-del', `−${diff.removed}`));
      }
      control.append(el('strong', '', label), sub);
      host.append(control);
    }
    if (!visible.length) host.append(el('p', 'empty', state.query ? 'No files match this search.' : 'No files in this view.'));
    const fileLabel = multiRoot ? (visible.length === 1 ? 'file snapshot' : 'file snapshots') : (visible.length === 1 ? 'file' : 'files');
    $('result-count').textContent = `${visible.length} ${fileLabel}`;
  }

  function renderStackedCard(heading, buckets) {
    const total = buckets.reduce((sum, b) => sum + b.count, 0);
    if (!total) return null;
    const card = el('div', 'stacked-card');
    card.append(el('h3', '', `${heading} (${total})`));
    const bar = el('div', 'stacked-bar');
    bar.setAttribute('role', 'img');
    bar.setAttribute('aria-label', `${heading}: ` + buckets.filter(b => b.count > 0).map(b => `${b.label} ${b.count}`).join(', '));
    for (const bucket of buckets) {
      if (!bucket.count) continue;
      const seg = el('span', 'stacked-seg ' + bucket.tone);
      seg.style.flex = String(bucket.count);
      seg.title = `${bucket.label}: ${bucket.count}`;
      bar.append(seg);
    }
    const legend = el('div', 'stacked-legend');
    for (const bucket of buckets) {
      if (!bucket.count) continue;
      const item = el('span', 'legend-item');
      item.append(el('span', 'legend-dot ' + bucket.tone), document.createTextNode(`${bucket.label} ${bucket.count}`));
      legend.append(item);
    }
    card.append(bar, legend);
    return card;
  }

  function renderSummaryHero() {
    const host = $('summary-hero');
    host.replaceChildren();
    if (!visuals?.hero) return;
    const hero = visuals.hero;
    const strip = el('div', 'kpi-strip');
    const modeLabel = hero.mode === 'comparison' ? 'View comparison' : hero.mode === 'snapshot' ? 'View snapshot' : 'Change review';
    strip.append(el('span', 'kpi-pill violet', modeLabel));
    strip.append(el('span', 'kpi-pill', `${hero.files_count} ${hero.files_count === 1 ? 'file' : 'files'}`));
    const highCount = hero.severity_buckets.filter(b => ['critical', 'high'].includes(b.key)).reduce((s, b) => s + b.count, 0);
    const medCount = hero.severity_buckets.filter(b => b.key === 'medium').reduce((s, b) => s + b.count, 0);
    const findTone = highCount ? 'danger' : medCount ? 'amber' : 'green';
    strip.append(el('span', 'kpi-pill ' + findTone, `${hero.findings_total} ${hero.findings_total === 1 ? 'finding' : 'findings'}`));
    if (hero.risk_rating) {
      const rTone = hero.risk_rating === 'high' ? 'danger' : hero.risk_rating === 'medium' ? 'amber' : hero.risk_rating === 'low' ? 'green' : 'violet';
      strip.append(el('span', 'kpi-pill ' + rTone, `Risk: ${title(hero.risk_rating)} · ${title(hero.risk_coverage || 'unknown')}`));
    }
    if (hero.unresolved_references > 0) {
      strip.append(el('span', 'kpi-pill amber', `${hero.unresolved_references} unresolved exprs`));
    }
    if (hero.unsupported_languages && hero.unsupported_languages.files_count > 0) {
      const u = hero.unsupported_languages;
      const exts = (u.extensions || []).slice(0, 4).join(', ');
      const pill = el(
        'span',
        'kpi-pill amber',
        `Unsupported language · ${u.files_count} ${u.files_count === 1 ? 'code file' : 'code files'}${exts ? ` (${exts})` : ''}`
      );
      pill.dataset.badge = 'unsupported-language';
      const listed = (u.sample_paths || []).join(', ');
      const extra = u.omitted_paths > 0 ? ` (+${u.omitted_paths} more)` : '';
      pill.title = `No registered grammar for ${u.files_count} touched code ${u.files_count === 1 ? 'file' : 'files'}: ${listed}${extra}. AST metrics, anti-slop rules and call-flow analysis are skipped for these files.`;
      strip.append(pill);
    }
    host.append(strip);

    if (hero.unsupported_languages && hero.unsupported_languages.files_count > 0) {
      const u = hero.unsupported_languages;
      const notice = el('article', 'verify-card amber hero-notice');
      notice.dataset.viz = 'unsupported-language-notice';
      const body = el('div', 'verify-body');
      const head = el('div', 'verify-head');
      const exts = (u.extensions || []).join(', ');
      head.append(
        el('span', 'verify-tag', 'UNSUPPORTED LANGUAGE'),
        badge(`${u.files_count} ${u.files_count === 1 ? 'code file' : 'code files'}${exts ? ` · ${exts}` : ''}`, 'medium')
      );
      const listed = (u.sample_paths || []).join(', ');
      const extra = u.omitted_paths > 0 ? ` (+${u.omitted_paths} more)` : '';
      body.append(
        head,
        el('div', 'verify-title', 'No registered grammar covers these touched code files — AST metrics, anti-slop rules and call-flow blast radius are skipped for them.'),
        el('p', 'verify-detail', `Skipped code paths: ${listed}${extra}. Skipped checks are explicit coverage gaps, not a clean-code verdict.`)
      );
      notice.append(body);
      host.append(notice);
    }

    const grid = el('div', 'stacked-grid');
    const findingBar = renderStackedCard(
      hero.lifecycle_buckets.length ? 'Findings lifecycle' : 'Findings by severity',
      hero.lifecycle_buckets.length ? hero.lifecycle_buckets : hero.severity_buckets
    );
    const checkBar = renderStackedCard('Audit check coverage', hero.check_buckets);
    const critBar = renderStackedCard('Acceptance criteria', hero.criterion_buckets);
    for (const card of [findingBar, checkBar, critBar]) if (card) grid.append(card);
    if (grid.childElementCount) host.append(grid);

    if (visuals.verify_items?.length) {
      const list = el('div', 'verify-list');
      list.dataset.viz = 'verify-cards';
      for (const item of visuals.verify_items) {
        const card = el('article', 'verify-card ' + item.tone);
        const body = el('div', 'verify-body');
        const head = el('div', 'verify-head');
        head.append(el('span', 'verify-tag', 'VERIFY'), badge(item.badge, item.tone === 'danger' ? 'high' : 'medium'));
        body.append(head, el('div', 'verify-title', item.title));
        if (item.detail) body.append(el('p', 'verify-detail', item.detail));
        const chip = button(item.chip_label, () => jumpTo({
          pass: item.target_pass,
          regionId: item.region_id,
          criterionId: item.criterion_id
        }), 'jump-chip');
        card.append(body, chip);
        list.append(card);
      }
      if (hero.verify_overflow > 0) {
        list.append(el('p', 'viz-caption', `+${hero.verify_overflow} additional medium/high item(s) available in the Audit, Conformance and Blast radius tabs.`));
      }
      host.append(list);
    }
    const radarCard = buildCollisionRadarCard();
    if (radarCard) host.append(radarCard);
  }

  function buildCollisionRadarCard() {
    const radar = visuals?.collision_radar;
    if (!radar || !radar.views?.length) return null;
    const card = el('section', 'viz-card');
    card.dataset.viz = 'collision-radar';

    const header = el('div', 'viz-header');
    const titleWrap = el('div', 'kpi-strip');
    titleWrap.append(
      el('h3', 'viz-title', 'Peer-view collision radar'),
      el('span', 'kpi-pill', `Target: ${radar.target_view} @ ${radar.target_state.slice(0, 10)}`)
    );
    if (radar.semantic_pairs) titleWrap.append(el('span', 'kpi-pill violet', `${radar.semantic_pairs} semantic`));
    if (radar.conflict_pairs) titleWrap.append(el('span', 'kpi-pill danger', `${radar.conflict_pairs} conflict`));
    if (radar.shared_pairs) titleWrap.append(el('span', 'kpi-pill amber', `${radar.shared_pairs} shared`));
    titleWrap.append(el('span', 'kpi-pill green', `${radar.clean_pairs} clean`));
    header.append(titleWrap);
    card.append(header, el('p', 'verify-title', radar.headline));

    if (radar.recommended_order?.length) {
      const order = el('div', 'radar-order');
      order.append(el('span', '', 'Suggested landing order (heuristic):'));
      radar.recommended_order.forEach((name, idx) => {
        if (idx) order.append(el('span', '', '→'));
        order.append(el('span', 'radar-step' + (name === radar.focus_view ? ' focus' : ''), name));
      });
      card.append(order);
    }

    const pairBar = renderStackedCard('Peer pair distribution', [
      { key: 'semantic', label: 'Semantic break', count: radar.semantic_pairs, tone: 'violet' },
      { key: 'conflict', label: 'Conflict', count: radar.conflict_pairs, tone: 'danger' },
      { key: 'shared', label: 'Shared files', count: radar.shared_pairs, tone: 'amber' },
      { key: 'clean', label: 'Clean', count: radar.clean_pairs, tone: 'green' }
    ]);
    if (pairBar) card.append(pairBar);

    const pairLookup = new Map();
    for (const pair of radar.pairs) {
      pairLookup.set(pair.view_a + '\0' + pair.view_b, pair);
      pairLookup.set(pair.view_b + '\0' + pair.view_a, pair);
    }

    let filterStatus = 'all';
    const defaultPair = radar.pairs.find(p => (p.view_a === radar.focus_view || p.view_b === radar.focus_view) && p.status === 'semantic')
      || radar.pairs.find(p => (p.view_a === radar.focus_view || p.view_b === radar.focus_view) && p.status === 'conflict')
      || radar.pairs.find(p => p.view_a === radar.focus_view || p.view_b === radar.focus_view)
      || radar.pairs[0] || null;
    let selectedPair = defaultPair;

    const filterRow = el('div', 'radar-filters');
    const filterButtons = new Map();
    for (const [key, label] of [
      ['all', `All pairs (${radar.total_pairs})`],
      ['semantic', `⚡ Semantic (${radar.semantic_pairs})`],
      ['conflict', `× Conflict (${radar.conflict_pairs})`],
      ['shared', `⊙ Shared (${radar.shared_pairs})`],
      ['clean', `✓ Clean (${radar.clean_pairs})`]
    ]) {
      const btn = button(label, () => { filterStatus = key; drawMatrix(); }, 'radar-filter');
      filterButtons.set(key, btn);
      filterRow.append(btn);
    }
    card.append(filterRow);

    const frame = el('div', 'viz-frame');
    const inspector = el('div', 'radar-inspector');
    card.append(frame, inspector);

    const cellText = pair => {
      if (pair.status === 'semantic') return `⚡ ${pair.count}`;
      if (pair.status === 'conflict') return `× ${pair.count}`;
      if (pair.status === 'shared') return `⊙ ${pair.count}`;
      return '✓';
    };

    function drawInspector() {
      inspector.replaceChildren();
      if (!selectedPair) {
        inspector.append(el('p', 'viz-caption', 'Select a matrix cell to inspect pair collision evidence.'));
        return;
      }
      const p = selectedPair;
      const heading = el('h4');
      heading.append(
        el('code', '', `${p.view_a} ↔ ${p.view_b}`),
        badge(p.status === 'semantic' ? 'Semantic break' : p.status === 'conflict' ? 'Overlapping conflict' : p.status === 'shared' ? 'Shared files' : 'Clean', p.status === 'semantic' || p.status === 'conflict' ? 'high' : p.status === 'shared' ? 'medium' : 'resolved')
      );
      inspector.append(heading);
      if (!p.evidence.length) {
        inspector.append(el('p', 'viz-caption', 'No shared modified files and no statically detected cross-view callable signature breaks.'));
      } else {
        const ul = el('ul', 'radar-evidence');
        for (const ev of p.evidence) {
          const li = el('li');
          li.append(badge(title(ev.kind), ev.kind === 'shared' ? 'medium' : 'high'), document.createTextNode(' '), el('code', '', ev.path), document.createTextNode(' — ' + ev.detail));
          ul.append(li);
        }
        inspector.append(ul);
      }
    }

    function drawMatrix() {
      for (const [key, btn] of filterButtons) btn.setAttribute('aria-pressed', String(key === filterStatus));
      frame.replaceChildren();
      const table = el('table', 'radar-matrix');
      const thead = el('thead'), hr = el('tr');
      hr.append(el('th', '', 'View'));
      for (const v of radar.views) {
        const th = el('th', '', clip(v.name, 16));
        th.scope = 'col';
        th.title = `${v.name} (${v.own_changes} changes · ${v.touched_files} files)`;
        hr.append(th);
      }
      thead.append(hr);
      table.append(thead);

      const tbody = el('tbody');
      for (const rowView of radar.views) {
        const tr = el('tr');
        const rh = el('th');
        rh.scope = 'row';
        rh.append(el('span', '', rowView.name));
        if (rowView.is_focus) { rh.append(document.createTextNode(' '), badge('Focus', 'changed')); }
        tr.append(rh);
        for (const colView of radar.views) {
          const td = el('td');
          if (rowView.name === colView.name) {
            const diag = el('span', 'radar-cell diag', '—');
            td.append(diag);
          } else {
            const pair = pairLookup.get(rowView.name + '\0' + colView.name);
            const dim = filterStatus !== 'all' && pair.status !== filterStatus;
            const active = selectedPair && ((selectedPair.view_a === pair.view_a && selectedPair.view_b === pair.view_b) || (selectedPair.view_a === pair.view_b && selectedPair.view_b === pair.view_a));
            const cell = button(cellText(pair), () => { selectedPair = pair; drawMatrix(); drawInspector(); }, 'radar-cell ' + pair.status + (dim ? ' dim' : ''));
            cell.setAttribute('aria-pressed', String(!!active));
            cell.setAttribute('aria-label', `${rowView.name} vs ${colView.name}: ${pair.status}`);
            cell.dataset.pairStatus = pair.status;
            td.append(cell);
          }
          tr.append(td);
        }
        tbody.append(tr);
      }
      table.append(tbody);
      frame.append(table);
    }

    drawMatrix();
    drawInspector();

    const notes = ['Computed locally from recorded view states, baseline line-interval diffs and supported static call signatures; not a compiler or runtime proof.'];
    if (radar.omitted_peers > 0) notes.push(`+${radar.omitted_peers} additional peer draft view(s) omitted (bounded to ${radar.views.length}).`);
    if (radar.diagnostics?.length) notes.push(...radar.diagnostics);
    card.append(el('p', 'viz-caption', notes.join(' ')));
    card.append(detail(`Collision matrix as text (${radar.total_pairs} pairs)`, el('pre', '', radar.pairs.map(p => `${p.view_a} ↔ ${p.view_b}: ${p.status} (${p.count})`).join('\n'))));
    return card;
  }

  function squarifyTreemap(items, x, y, w, h) {
    const rects = [];
    const total = items.reduce((s, it) => s + Math.max(1, it.weight), 0);
    if (!total || w <= 0 || h <= 0) return rects;
    const scaled = items.map(it => ({ ...it, area: (Math.max(1, it.weight) / total) * w * h }));
    let rx = x, ry = y, rw = w, rh = h, idx = 0;
    while (idx < scaled.length) {
      const horizontal = rw >= rh;
      const side = horizontal ? rh : rw;
      let row = [scaled[idx++]], rowArea = row[0].area;
      const worst = (arr, area) => {
        const s2 = side * side;
        let maxR = 0;
        for (const it of arr) {
          const r = Math.max((s2 * it.area) / (area * area), (area * area) / (s2 * it.area));
          if (r > maxR) maxR = r;
        }
        return maxR;
      };
      while (idx < scaled.length) {
        const next = scaled[idx];
        const nextRow = [...row, next];
        const nextArea = rowArea + next.area;
        if (worst(nextRow, nextArea) <= worst(row, rowArea)) {
          row = nextRow; rowArea = nextArea; idx++;
        } else break;
      }
      const thickness = side > 0 ? rowArea / side : 0;
      let offset = 0;
      for (const it of row) {
        const len = thickness > 0 ? it.area / thickness : 0;
        if (horizontal) rects.push({ item: it, x: rx, y: ry + offset, w: thickness, h: len });
        else rects.push({ item: it, x: rx + offset, y: ry, w: len, h: thickness });
        offset += len;
      }
      if (horizontal) { rx += thickness; rw = Math.max(0, rw - thickness); }
      else { ry += thickness; rh = Math.max(0, rh - thickness); }
    }
    return rects;
  }

  function buildComponentTreemap() {
    const map = visuals?.treemap;
    if (!map?.tiles?.length) return null;
    const card = el('section', 'viz-card');
    card.dataset.viz = 'component-treemap';
    const header = el('div', 'viz-header');
    header.append(
      el('h3', 'viz-title', 'Component & file footprint'),
      el('span', 'kpi-pill', `${map.component_count} ${map.component_count === 1 ? 'component' : 'components'} · ${map.total_files} ${map.total_files === 1 ? 'file' : 'files'}`)
    );
    card.append(header);

    const W = 860, H = map.tiles.length <= 4 ? 140 : 220, PAD = 4;
    const svg = svgEl('svg', { class: 'viz-svg', viewBox: `0 0 ${W} ${H}`, role: 'img', 'aria-label': `Component and file footprint treemap for ${map.tiles.length} files` });
    const palette = tile => {
      if (tile.max_severity === 'critical' || tile.max_severity === 'high') return { fill: '#35112c', stroke: '#ff4ea8', tag: '#ff8ec9' };
      if (tile.max_severity === 'medium') return { fill: '#302216', stroke: '#ffd166', tag: '#ffd97d' };
      if (tile.max_severity === 'low') return { fill: '#221442', stroke: '#8c2eff', tag: '#d8b4fe' };
      if (tile.status === 'added') return { fill: '#0d2b22', stroke: '#4ade80', tag: '#6ee7b7' };
      if (tile.status === 'removed') return { fill: '#2b1320', stroke: '#f472b6', tag: '#f9a8d4' };
      return { fill: '#151238', stroke: '#6c7cff', tag: '#bfdbfe' };
    };
    const rects = squarifyTreemap(map.tiles, PAD, PAD, W - PAD * 2, H - PAD * 2);
    for (const r of rects) {
      const tile = r.item, p = palette(tile);
      const tx = r.x + 2, ty = r.y + 2, tw = Math.max(2, r.w - 4), th = Math.max(2, r.h - 4);
      const g = svgEl('g', { class: 'svg-node' });
      g.append(svgEl('title', {}, `${tile.path} (${tile.component}) · ${tile.status} · ${tile.findings_count} findings · ${tile.changed_functions} changed functions`));
      g.append(svgEl('rect', { x: tx, y: ty, width: tw, height: th, rx: 6, fill: p.fill, stroke: p.stroke, 'stroke-width': 1.25 }));
      if (tw >= 88 && th >= 36) {
        const maxChars = Math.max(8, Math.floor((tw - 14) / 7));
        g.append(svgEl('text', { x: tx + 8, y: ty + 18, fill: '#f4eefe', 'font-size': 12, 'font-weight': 600, 'font-family': 'var(--code)' }, clip(tile.label, maxChars)));
        if (th >= 54) {
          const meta = `${tile.component}${tile.findings_count ? ` · ${tile.findings_count}F` : ''}${tile.changed_functions ? ` · ${tile.changed_functions}fn` : ''}`;
          g.append(svgEl('text', { x: tx + 8, y: ty + 35, fill: p.tag, 'font-size': 10.5 }, clip(meta, maxChars + 4)));
        }
      } else if (tw >= 40 && th >= 22) {
        g.append(svgEl('text', { x: tx + 5, y: ty + 15, fill: '#f4eefe', 'font-size': 10, 'font-family': 'var(--code)' }, clip(tile.path.split('/').pop(), Math.max(4, Math.floor((tw - 8) / 6.5)))));
      }
      interactive(g, `Inspect ${tile.path}`, () => jumpTo({
        pass: 'slop',
        regionId: tile.region_id,
        path: tile.path,
        query: '',
        filter: tile.findings_count ? 'concerns' : 'all'
      }));
      svg.append(g);
    }
    const frame = el('div', 'viz-frame');
    frame.append(svg);
    card.append(frame);

    const legend = el('div', 'viz-legend');
    for (const [tone, text] of [['danger', 'High/critical finding'], ['amber', 'Medium finding'], ['violet', 'Low finding'], ['green', 'Added (no findings)'], ['blue', 'Modified/other (no findings)']]) {
      const item = el('span', 'legend-item');
      item.append(el('span', 'legend-dot ' + tone), document.createTextNode(text));
      legend.append(item);
    }
    card.append(legend);
    if (map.omitted_files > 0) card.append(el('p', 'viz-caption', `Showing top ${map.tiles.length} of ${map.total_files} files (${map.omitted_files} omitted; full inventory in JSON). Tile area reflects measured code lines or region density.`));
    else card.append(el('p', 'viz-caption', 'Tile area reflects measured code lines (or region density when line metrics are absent). Click a tile to inspect that file.'));
    const fallback = el('pre', '', map.tiles.map(t => `${t.path} [${t.component}] · ${t.status} · ${t.findings_count} findings · ${t.changed_functions} changed fn`).join('\n'));
    card.append(detail(`Footprint as text (${map.tiles.length} files)`, fallback));
    return card;
  }

  function buildMetricDeltaChart() {
    const seriesList = visuals?.metric_deltas;
    if (!seriesList?.length) return null;
    const card = el('section', 'viz-card');
    card.dataset.viz = 'metric-deltas';
    const header = el('div', 'viz-header');
    header.append(el('h3', 'viz-title', viewSnapshot ? 'Recorded metric distribution' : 'Before → after metric deltas'));
    const controls = el('div', 'viz-controls');
    const picker = el('select');
    picker.setAttribute('aria-label', 'Choose metric chart');
    for (const s of seriesList) {
      const opt = el('option', '', `${s.title} (${viewSnapshot ? s.total_rows + ' obs' : s.changed_rows + ' changed · ' + s.total_rows + ' obs'})`);
      opt.value = s.metric_id;
      picker.append(opt);
    }
    controls.append(picker);
    header.append(controls);
    card.append(header);

    const frame = el('div', 'viz-frame');
    const caption = el('p', 'viz-caption');
    const textHost = el('div');
    card.append(frame, caption, textHost);

    function draw(metricKey) {
      const series = seriesList.find(s => s.metric_id === metricKey) || seriesList[0];
      frame.replaceChildren();
      textHost.replaceChildren();
      const rows = series.rows;
      const W = 860, ROW_H = 30, TOP = 26, BOT = 14, LABEL_W = 240, RIGHT_W = 165;
      const PLOT_X = LABEL_W + 10, PLOT_W = W - PLOT_X - RIGHT_W;
      const H = TOP + rows.length * ROW_H + BOT;
      const svg = svgEl('svg', { class: 'viz-svg', viewBox: `0 0 ${W} ${H}`, role: 'img', 'aria-label': `${series.title} bar chart` });
      const hasNeg = rows.some(r => r.status === 'delta' && r.delta < 0);
      const maxAbs = Math.max(1, ...rows.map(r => {
        if (r.status === 'delta') return Math.abs(r.delta || 0);
        if (r.status === 'new' || r.status === 'snapshot') return Math.abs(r.after || 0);
        if (r.status === 'removed') return Math.abs(r.before || 0);
        return 0;
      }));
      const zeroX = hasNeg ? PLOT_X + PLOT_W * 0.45 : PLOT_X;
      const posSpan = PLOT_X + PLOT_W - zeroX;
      const negSpan = zeroX - PLOT_X;

      svg.append(svgEl('text', { x: 8, y: 16, fill: '#c4b9da', 'font-size': 10.5, 'font-weight': 600 }, 'SUBJECT'));
      svg.append(svgEl('text', { x: zeroX, y: 16, fill: '#c4b9da', 'font-size': 10.5, 'text-anchor': hasNeg ? 'middle' : 'start' }, viewSnapshot ? `MEASURED (${series.unit.toUpperCase()})` : hasNeg ? '− IMPROVED   |   + GREW' : `DELTA / VALUE (${series.unit.toUpperCase()})`));
      svg.append(svgEl('text', { x: W - 8, y: 16, fill: '#c4b9da', 'font-size': 10.5, 'font-weight': 600, 'text-anchor': 'end' }, viewSnapshot ? 'SNAPSHOT' : 'BEFORE → AFTER'));
      svg.append(svgEl('line', { x1: zeroX, y1: TOP - 4, x2: zeroX, y2: H - BOT + 2, stroke: '#ffffff38', 'stroke-dasharray': '3 3' }));

      rows.forEach((row, index) => {
        const y = TOP + index * ROW_H;
        const g = svgEl('g', { class: row.region_id ? 'svg-bar-row' : '' });
        g.append(svgEl('title', {}, `${row.subject} (${row.path}) · before=${shown(row.before)} · after=${shown(row.after)} · status=${row.status}`));
        g.append(svgEl('rect', { class: 'row-hit', x: 0, y, width: W, height: ROW_H - 2, rx: 4, fill: index % 2 ? '#ffffff05' : 'transparent' }));
        g.append(svgEl('text', { x: 8, y: y + 19, fill: '#f4eefe', 'font-size': 11.5, 'font-family': 'var(--code)' }, clip(row.subject, 29)));

        const barY = y + 8, barH = 12;
        if (row.status === 'unavailable') {
          g.append(svgEl('rect', { x: zeroX + 4, y: barY - 1, width: 122, height: barH + 2, rx: 4, fill: '#22183a', stroke: '#8c7aa8', 'stroke-dasharray': '3 2' }));
          g.append(svgEl('text', { x: zeroX + 10, y: y + 18, fill: '#d8b4fe', 'font-size': 10 }, 'Unavailable (not 0)'));
        } else if (row.status === 'delta') {
          const d = row.delta || 0;
          if (d > 0) {
            const bw = Math.max(4, (d / maxAbs) * posSpan);
            g.append(svgEl('rect', { x: zeroX, y: barY, width: bw, height: barH, rx: 3, fill: '#ff4ea8' }));
          } else if (d < 0) {
            const bw = Math.max(4, (Math.abs(d) / maxAbs) * negSpan);
            g.append(svgEl('rect', { x: zeroX - bw, y: barY, width: bw, height: barH, rx: 3, fill: '#4ade80' }));
          } else {
            g.append(svgEl('circle', { cx: zeroX, cy: barY + barH / 2, r: 3.5, fill: '#8a82a6' }));
          }
        } else if (row.status === 'new' || row.status === 'snapshot') {
          const v = row.after || 0;
          const bw = Math.max(4, (v / maxAbs) * posSpan);
          g.append(svgEl('rect', { x: zeroX, y: barY, width: bw, height: barH, rx: 3, fill: row.status === 'new' ? '#8c2eff' : '#60a5fa' }));
        } else if (row.status === 'removed') {
          const v = row.before || 0;
          const bw = Math.max(4, (v / maxAbs) * (hasNeg ? negSpan : posSpan));
          g.append(svgEl('rect', { x: hasNeg ? zeroX - bw : zeroX, y: barY, width: bw, height: barH, rx: 3, fill: '#4ade80' }));
        }

        const readout = row.status === 'unavailable' ? 'Unavailable'
          : row.status === 'snapshot' ? `${row.after} ${series.unit}`
          : row.status === 'new' ? `New · ${row.after}`
          : row.status === 'removed' ? `Removed · ${row.before}`
          : `${row.before} → ${row.after} (${row.delta > 0 ? '+' : ''}${row.delta})`;
        const rColor = row.status === 'delta' && row.delta > 0 ? '#ff8ec9'
          : (row.status === 'delta' && row.delta < 0) || row.status === 'removed' ? '#6ee7b7'
          : row.status === 'new' ? '#d8b4fe' : '#c4b9da';
        g.append(svgEl('text', { x: W - 8, y: y + 19, fill: rColor, 'font-size': 11, 'font-family': 'var(--code)', 'text-anchor': 'end' }, readout));

        if (row.region_id) {
          interactive(g, `Inspect ${row.subject} in ${row.path}`, () => jumpTo({ pass: 'slop', regionId: row.region_id }));
        }
        svg.append(g);
      });
      frame.append(svg);

      const notes = [`${series.total_rows} recorded observation(s)`];
      if (!viewSnapshot) notes.push(`${series.changed_rows} changed`);
      if (series.unavailable_rows) notes.push(`${series.unavailable_rows} unavailable (never plotted as zero)`);
      if (series.omitted_rows) notes.push(`${series.omitted_rows} further row(s) omitted; full data in JSON`);
      caption.textContent = notes.join(' · ') + '. Click any row to inspect its source region.';
      textHost.append(detail(`Metric chart as text (${rows.length} rows)`, el('pre', '', rows.map(r => `${r.subject} (${r.path}): before=${shown(r.before)} after=${shown(r.after)} delta=${shown(r.delta)} [${r.status}]`).join('\n'))));
    }

    picker.addEventListener('change', () => draw(picker.value));
    draw(seriesList[0].metric_id);
    return card;
  }

  function buildRiskGauges() {
    const gauges = visuals?.risk_gauges;
    if (!gauges?.length) return null;
    const card = el('section', 'viz-card');
    card.dataset.viz = 'risk-gauges';
    const header = el('div', 'viz-header');
    header.append(
      el('h3', 'viz-title', 'Risk policy threshold gauges'),
      el('span', 'kpi-pill violet', `Profile: ${risk?.model?.profile?.name || 'default'}`)
    );
    card.append(header);

    const grid = el('div', 'gauge-grid');
    for (const g of gauges) {
      const box = el('div', 'gauge-card');
      const top = el('div', 'gauge-top');
      const valText = g.value === null || g.value === undefined ? 'Unavailable' : `${g.value} ${g.unit}`;
      top.append(el('span', 'gauge-label', g.label), el('span', 'gauge-val', valText));
      box.append(top);

      const W = 260, H = 26, Y = 8, BH = 10;
      const svg = svgEl('svg', { class: 'viz-svg', viewBox: `0 0 ${W} ${H}`, role: 'img', 'aria-label': `${g.label}: ${valText}` });
      const scaleMax = Math.max(1, g.value || 0, g.moderate || 0, g.high || 0) * 1.15;
      const xOf = v => Math.min(W - 2, Math.max(0, (v / scaleMax) * (W - 4) + 2));

      svg.append(svgEl('rect', { x: 2, y: Y, width: W - 4, height: BH, rx: 5, fill: '#1b1338' }));
      if (g.moderate !== null && g.moderate !== undefined) {
        const mx = xOf(g.moderate);
        svg.append(svgEl('rect', { x: mx, y: Y, width: Math.max(0, W - 2 - mx), height: BH, rx: 3, fill: '#ffd16618' }));
      }
      if (g.high !== null && g.high !== undefined) {
        const hx = xOf(g.high);
        svg.append(svgEl('rect', { x: hx, y: Y, width: Math.max(0, W - 2 - hx), height: BH, rx: 3, fill: '#ff4ea822' }));
      }
      if (g.value === null || g.value === undefined) {
        svg.append(svgEl('rect', { x: 4, y: Y + 1, width: 92, height: BH - 2, rx: 3, fill: '#22183a', stroke: '#8c7aa8', 'stroke-dasharray': '3 2' }));
      } else {
        const fill = g.status === 'high' ? '#ff4ea8' : g.status === 'medium' ? '#ffd166' : '#4ade80';
        const bw = g.value === 0 ? 4 : Math.max(6, xOf(g.value) - 2);
        svg.append(svgEl('rect', { x: 2, y: Y + 1, width: bw, height: BH - 2, rx: 4, fill }));
      }
      if (g.moderate !== null && g.moderate !== undefined) {
        const mx = xOf(g.moderate);
        svg.append(svgEl('line', { x1: mx, y1: 3, x2: mx, y2: H - 3, stroke: '#ffd166', 'stroke-width': 1.5, 'stroke-dasharray': '2 2' }));
      }
      if (g.high !== null && g.high !== undefined) {
        const hx = xOf(g.high);
        svg.append(svgEl('line', { x1: hx, y1: 3, x2: hx, y2: H - 3, stroke: '#ff4ea8', 'stroke-width': 1.5, 'stroke-dasharray': '2 2' }));
      }
      box.append(svg);

      const thresholds = [];
      if (g.moderate !== null && g.moderate !== undefined) thresholds.push(`mod ≥${g.moderate}`);
      if (g.high !== null && g.high !== undefined) thresholds.push(`high ≥${g.high}`);
      box.append(el('p', 'gauge-note', (thresholds.length ? thresholds.join(' · ') + ' — ' : '') + g.note));
      grid.append(box);
    }
    card.append(grid);
    return card;
  }

  function buildCallFlowDiagram(options = {}) {
    const cf = visuals?.call_flow;
    if (!cf || (!cf.changed.length && !cf.callers.length && !cf.callees.length)) return null;
    const card = el('section', 'viz-card');
    card.dataset.viz = 'call-flow';

    // Build stable node & edge catalog ONCE so node coordinates never jump across Before / After / Broken.
    const allNodes = new Map();
    const roleOf = new Map();
    for (const [role, list] of [['caller', cf.callers], ['changed', cf.changed], ['callee', cf.callees]]) {
      for (const n of list) {
        if (!allNodes.has(n.id)) {
          allNodes.set(n.id, n);
          roleOf.set(n.id, role);
        }
      }
    }
    const allEdges = cf.edges.filter(e => allNodes.has(e.from) && allNodes.has(e.to));

    // Detect unambiguous possible moves: same short name removed from one file and added in another.
    const removedByLabel = new Map();
    const addedByLabel = new Map();
    for (const n of cf.changed) {
      if (n.change === 'removed') {
        if (!removedByLabel.has(n.label)) removedByLabel.set(n.label, []);
        removedByLabel.get(n.label).push(n);
      } else if (n.change === 'added') {
        if (!addedByLabel.has(n.label)) addedByLabel.set(n.label, []);
        addedByLabel.get(n.label).push(n);
      }
    }
    const possibleMove = new Map();
    const movePairs = [];
    for (const [label, remList] of removedByLabel.entries()) {
      const addList = addedByLabel.get(label);
      if (remList.length === 1 && addList?.length === 1 && remList[0].path !== addList[0].path) {
        possibleMove.set(remList[0].id, { peer: addList[0], dir: 'to' });
        possibleMove.set(addList[0].id, { peer: remList[0], dir: 'from' });
        movePairs.push({ from: remList[0].id, to: addList[0].id, label });
      }
    }

    // Separate functions participating in at least one resolved call (or possible move)
    // from those with no resolved direct calls shown.
    const connectedIds = new Set();
    for (const e of allEdges) { connectedIds.add(e.from); connectedIds.add(e.to); }
    for (const p of movePairs) { connectedIds.add(p.from); connectedIds.add(p.to); }

    const callersList = cf.callers.filter(n => connectedIds.has(n.id));
    const changedConnected = cf.changed.filter(n => connectedIds.has(n.id));
    const calleesList = cf.callees.filter(n => connectedIds.has(n.id));
    const noResolvedList = cf.changed.filter(n => !connectedIds.has(n.id));

    // Sub-layer changed functions left-to-right (cycle-safe Sugiyama depth) when changed functions call each other.
    const chIds = new Set(changedConnected.map(n => n.id));
    const chAdj = new Map([...chIds].map(id => [id, []]));
    for (const e of allEdges) {
      if (e.from !== e.to && chIds.has(e.from) && chIds.has(e.to) && !chAdj.get(e.from).includes(e.to)) {
        chAdj.get(e.from).push(e.to);
      }
    }
    const dfsColor = new Map();
    const backEdges = new Set();
    function markCycles(u) {
      dfsColor.set(u, 1);
      for (const v of chAdj.get(u) || []) {
        const st = dfsColor.get(v) || 0;
        if (st === 1) backEdges.add(u + '\0' + v);
        else if (st === 0) markCycles(v);
      }
      dfsColor.set(u, 2);
    }
    for (const id of chIds) if (!dfsColor.get(id)) markCycles(id);
    const chDepth = new Map([...chIds].map(id => [id, 0]));
    const MAX_CH_SUB = 2;
    for (let pass = 0; pass < chIds.size; pass++) {
      let moved = false;
      for (const u of chIds) {
        for (const v of chAdj.get(u) || []) {
          if (backEdges.has(u + '\0' + v)) continue;
          const next = Math.min(MAX_CH_SUB, chDepth.get(u) + 1);
          if (next > chDepth.get(v)) { chDepth.set(v, next); moved = true; }
        }
      }
      if (!moved) break;
    }
    const maxChDepth = chIds.size ? Math.max(...chDepth.values()) : 0;

    // Build stable columns: Left = Callers, Center = Changed (1..3 sub-layers), Right = Callees.
    const columns = [];
    if (callersList.length) {
      columns.push({ title: 'CALLERS', subtitle: 'What could be affected?', items: callersList });
    }
    if (changedConnected.length) {
      for (let d = 0; d <= maxChDepth; d++) {
        const bucket = changedConnected.filter(n => chDepth.get(n.id) === d);
        if (!bucket.length) continue;
        columns.push({
          title: maxChDepth === 0 ? 'CHANGED FUNCTIONS' : d === 0 ? 'CHANGED · ENTRY' : `CHANGED · CALLED (${d})`,
          subtitle: d === 0 ? 'What changed?' : 'Called by changed fns',
          items: bucket
        });
      }
    }
    if (calleesList.length) {
      columns.push({ title: 'CALLEES', subtitle: 'What does this depend on?', items: calleesList });
    }

    // Layout nodes grouped by file/module inside each column with stable coordinates.
    const NODE_W = columns.length >= 4 ? 174 : 196;
    const NODE_H = 38;
    const GAP_Y = 7;
    const CLUSTER_PAD_X = 7;
    const CLUSTER_HEAD = 18;
    const CLUSTER_PAD_B = 7;
    const CLUSTER_GAP = 10;
    const COL_GAP = columns.length >= 4 ? 62 : 84;
    const PAD = 14, TOP = 42, BOT = 16;

    const clusterW = NODE_W + CLUSTER_PAD_X * 2;
    const layeredW = columns.length ? PAD * 2 + columns.length * clusterW + (columns.length - 1) * COL_GAP : 620;
    const W = Math.max(580, layeredW);

    const pos = new Map();
    const clusters = [];
    const colMeta = [];
    let maxColBottom = TOP;

    columns.forEach((col, ci) => {
      const colX = PAD + ci * (clusterW + COL_GAP);
      colMeta.push({ x: colX, title: col.title, subtitle: col.subtitle, count: col.items.length });
      const byFile = new Map();
      for (const n of col.items) {
        if (!byFile.has(n.path)) byFile.set(n.path, []);
        byFile.get(n.path).push(n);
      }
      const groups = [...byFile.entries()].sort((a, b) => a[0].localeCompare(b[0]));
      let y = TOP;
      for (const [path, items] of groups) {
        items.sort((a, b) => (a.start_line || 0) - (b.start_line || 0) || a.label.localeCompare(b.label));
        const groupTop = y;
        y += CLUSTER_HEAD;
        for (const node of items) {
          pos.set(node.id, { x: colX + CLUSTER_PAD_X, y, w: NODE_W, h: NODE_H, col: ci, node });
          y += NODE_H + GAP_Y;
        }
        y = y - GAP_Y + CLUSTER_PAD_B;
        clusters.push({ x: colX, y: groupTop, w: clusterW, h: y - groupTop, label: path.split('/').slice(-2).join('/') });
        y += CLUSTER_GAP;
      }
      maxColBottom = Math.max(maxColBottom, y);
    });

    let cursorY = columns.length ? maxColBottom + 10 : PAD;
    let noResolvedHeader = null;
    if (noResolvedList.length) {
      const sW = 186, sH = 36, sGapX = 10, sGapY = 8;
      const perRow = Math.max(1, Math.floor((W - PAD * 2 + sGapX) / (sW + sGapX)));
      noResolvedHeader = {
        x: PAD,
        y: cursorY + 11,
        text: `NO RESOLVED DIRECT CALLS SHOWN (${noResolvedList.length})`,
        note: cf.unresolved_references > 0
          ? `${cf.unresolved_references} unresolved expression(s) excluded — absence of arrows does not prove a function has no callers or dependencies.`
          : 'No statically bound direct calls in this scope — does not prove dynamic or external callers are absent.'
      };
      cursorY += 34;
      const sorted = noResolvedList.slice().sort((a, b) => a.path.localeCompare(b.path) || (a.start_line || 0) - (b.start_line || 0));
      sorted.forEach((node, idx) => {
        const c = idx % perRow, r = Math.floor(idx / perRow);
        pos.set(node.id, { x: PAD + c * (sW + sGapX), y: cursorY + r * (sH + sGapY), w: sW, h: sH, col: -1, node });
      });
      cursorY += Math.ceil(sorted.length / perRow) * (sH + sGapY);
    }
    const H = Math.max(96, cursorY + BOT);

    // Header + controls (mode toggle + progressive hop filter when focused).
    const header = el('div', 'viz-header');
    const titleWrap = el('div', 'kpi-strip');
    titleWrap.append(
      el('h3', 'viz-title', options.compact ? 'Focused direct-call blast radius' : 'Direct-call blast radius'),
      el('span', 'kpi-pill', `${cf.checked_contracts} contract check${cf.checked_contracts === 1 ? '' : 's'}`)
    );
    if (cf.issue_count > 0) titleWrap.append(el('span', 'kpi-pill danger', `${cf.issue_count} contract break${cf.issue_count === 1 ? '' : 's'}`));
    if (movePairs.length > 0) titleWrap.append(el('span', 'kpi-pill amber', `${movePairs.length} possible ${movePairs.length === 1 ? 'move' : 'moves'}`));
    if (cf.unresolved_references > 0) titleWrap.append(el('span', 'kpi-pill amber', `${cf.unresolved_references} unresolved exprs (excluded)`));
    header.append(titleWrap);

    let mode = 'diff';
    let hopMode = options.focusNodeId ? '1hop' : 'all';
    const controls = el('div', 'viz-controls');
    const toggle = el('div', 'viz-toggle');
    const modes = [
      ['diff', 'After & diff'],
      ['before', 'Before'],
      ['broken', `Broken (${allEdges.filter(e => ['removed_target', 'inaccessible', 'contract_issue'].includes(e.status)).length})`]
    ];
    const modeButtons = new Map();
    for (const [key, label] of modes) {
      const btn = button(label, () => { mode = key; draw(); });
      modeButtons.set(key, btn);
      toggle.append(btn);
    }
    controls.append(toggle);

    const hopToggle = el('div', 'viz-toggle');
    const hopButtons = new Map();
    for (const [key, label] of [['1hop', '1 hop'], ['allhops', 'All hops'], ['all', 'Show all']]) {
      const btn = button(label, () => { hopMode = key; draw(); });
      hopButtons.set(key, btn);
      hopToggle.append(btn);
    }
    if (options.focusNodeId) controls.append(hopToggle);
    header.append(controls);
    card.append(header);

    const frame = el('div', 'viz-frame');
    const legend = el('div', 'viz-legend');
    for (const [tone, text] of [
      ['green', 'Node: added fn · Arrow: new call'],
      ['violet', 'Node: modified fn · Arrow: unchanged call'],
      ['danger', 'Node: removed · Arrow: contract break / inaccessible'],
      ['amber', 'Dotted amber: possible move (same name across files)'],
      ['blue', 'Caller / callee context']
    ]) {
      const item = el('span', 'legend-item');
      item.append(el('span', 'legend-dot ' + tone), document.createTextNode(text));
      legend.append(item);
    }
    const caption = el('p', 'viz-caption');
    const textHost = el('div');
    card.append(frame, legend, caption, textHost);

    function reachableNeighborhood(rootId, edges, maxHops) {
      const kept = new Set([rootId]);
      let frontier = new Set([rootId]);
      for (let step = 0; step < maxHops && frontier.size; step++) {
        const next = new Set();
        for (const e of edges) {
          if (frontier.has(e.from) && !kept.has(e.to)) { kept.add(e.to); next.add(e.to); }
          if (frontier.has(e.to) && !kept.has(e.from)) { kept.add(e.from); next.add(e.from); }
        }
        frontier = next;
      }
      return kept;
    }

    function draw() {
      for (const [key, btn] of modeButtons) btn.setAttribute('aria-pressed', String(key === mode));
      for (const [key, btn] of hopButtons) btn.setAttribute('aria-pressed', String(key === hopMode));
      frame.replaceChildren();
      textHost.replaceChildren();

      const activeEdges = allEdges.filter(e => {
        if (mode === 'before') return e.side === 'before' || e.side === 'both';
        if (mode === 'broken') return ['removed_target', 'inaccessible', 'contract_issue'].includes(e.status);
        return true;
      });
      const activeEdgeSet = new Set(activeEdges);
      const activeNodeIds = new Set(activeEdges.flatMap(e => [e.from, e.to]));
      const isNodeActiveInMode = n => {
        if (mode === 'broken') return activeNodeIds.has(n.id) || n.has_issue;
        if (mode === 'before') return n.sides.includes('before') || activeNodeIds.has(n.id);
        return true;
      };

      // Focus neighborhood filtering (progressive disclosure: 1 hop vs all hops vs show all).
      const focusId = options.focusNodeId && pos.has(options.focusNodeId) ? options.focusNodeId : null;
      let focusSet = null;
      if (focusId && hopMode !== 'all') {
        focusSet = reachableNeighborhood(focusId, activeEdges, hopMode === '1hop' ? 1 : 32);
        const mv = possibleMove.get(focusId);
        if (mv) focusSet.add(mv.peer.id);
      }

      const svg = svgEl('svg', { class: 'viz-svg', viewBox: `0 0 ${W} ${H}`, role: 'img', 'aria-label': 'Focused layered direct-call blast radius graph' });
      const uid = options.compact ? 'cf-focus-' : 'cf-sum-';
      const defs = svgEl('defs');
      for (const [id, color] of [['ok', '#9d8ec4'], ['bad', '#ff4ea8'], ['new', '#4ade80'], ['old', '#7e7599'], ['move', '#ffd166']]) {
        const marker = svgEl('marker', { id: `${uid}arrow-${id}`, viewBox: '0 0 10 10', refX: 8.5, refY: 5, markerWidth: 5.5, markerHeight: 5.5, orient: 'auto-start-reverse' });
        marker.append(svgEl('path', { d: 'M 0 1.5 L 9.5 5 L 0 8.5 z', fill: color }));
        defs.append(marker);
      }
      svg.append(defs);

      for (const cm of colMeta) {
        svg.append(svgEl('text', { x: cm.x, y: 17, fill: '#f4eefe', 'font-size': 10, 'font-weight': 700, 'letter-spacing': '0.05em' }, `${cm.title} (${cm.count})`));
        svg.append(svgEl('text', { x: cm.x, y: 30, fill: '#c4b9da', 'font-size': 8.5 }, cm.subtitle));
      }
      if (noResolvedHeader) {
        svg.append(svgEl('text', { x: noResolvedHeader.x, y: noResolvedHeader.y, fill: '#c4b9da', 'font-size': 9.5, 'font-weight': 700, 'letter-spacing': '0.05em' }, noResolvedHeader.text));
        svg.append(svgEl('text', { x: noResolvedHeader.x, y: noResolvedHeader.y + 13, fill: '#9f95bd', 'font-size': 8.5 }, noResolvedHeader.note));
      }

      const clusterLayer = svgEl('g');
      const edgeLayer = svgEl('g');
      const nodeLayer = svgEl('g');
      const labelLayer = svgEl('g');
      svg.append(clusterLayer, edgeLayer, nodeLayer, labelLayer);

      for (const c of clusters) {
        clusterLayer.append(
          svgEl('rect', { x: c.x, y: c.y, width: c.w, height: c.h, rx: 7, fill: '#0d0828', stroke: '#ffffff1c', 'stroke-width': 1 }),
          svgEl('text', { x: c.x + 8, y: c.y + 13, fill: '#b8aed4', 'font-size': 8.5, 'font-family': 'var(--code)' }, clip(c.label, 26))
        );
      }

      const edgeEls = [];
      const nodeEls = new Map();

      // Possible move connectors (subtle dotted amber).
      for (const mp of movePairs) {
        const a = pos.get(mp.from), b = pos.get(mp.to);
        if (!a || !b) continue;
        const faded = focusSet && !(focusSet.has(mp.from) && focusSet.has(mp.to));
        const sx = a.x + a.w / 2, sy = a.y + a.h;
        const tx = b.x + b.w / 2, ty = b.y;
        const midY = (sy + ty) / 2;
        const d = a.col === b.col
          ? `M ${a.x + a.w} ${a.y + a.h / 2} C ${a.x + a.w + 26} ${a.y + a.h / 2}, ${b.x + b.w + 26} ${b.y + b.h / 2}, ${b.x + b.w} ${b.y + b.h / 2}`
          : `M ${sx} ${sy} C ${sx} ${midY}, ${tx} ${midY}, ${tx} ${ty}`;
        const mg = svgEl('g', { class: 'svg-edge' + (faded ? ' faded' : '') });
        mg.dataset.from = mp.from; mg.dataset.to = mp.to;
        mg.append(
          svgEl('title', {}, `Possible move: ${mp.label} removed from ${a.node.path} and added in ${b.node.path}`),
          svgEl('path', { d, fill: 'none', stroke: '#ffd166', 'stroke-width': 1.25, 'stroke-dasharray': '3 3', 'marker-end': `url(#${uid}arrow-move)` })
        );
        edgeLayer.append(mg);
        edgeEls.push(mg);
      }

      // Thin directional call arrows (caller → callee).
      for (const edge of allEdges) {
        if (!activeEdgeSet.has(edge)) continue;
        const a = pos.get(edge.from), b = pos.get(edge.to);
        if (!a || !b) continue;
        const broken = ['removed_target', 'inaccessible', 'contract_issue'].includes(edge.status);
        const added = edge.status === 'added_edge';
        const removed = edge.status === 'removed_edge';
        const color = broken ? '#ff4ea8' : added ? '#4ade80' : removed ? '#7e7599' : '#9d8ec4';
        const marker = broken ? 'bad' : added ? 'new' : removed ? 'old' : 'ok';
        const inFocus = !focusSet || (focusSet.has(edge.from) && focusSet.has(edge.to));

        let d, lx, ly;
        if (edge.from === edge.to) {
          // Explicit recursion self-loop.
          const sx = a.x + a.w, sy = a.y + 10, tx = a.x + a.w, ty = a.y + a.h - 10;
          d = `M ${sx} ${sy} C ${sx + 26} ${sy - 12}, ${sx + 26} ${ty + 12}, ${tx} ${ty}`;
          lx = sx + 22; ly = a.y + a.h / 2;
        } else if (a.col === b.col) {
          const sx = a.x + a.w, sy = a.y + a.h / 2;
          const tx = b.x + b.w, ty = b.y + b.h / 2;
          const bend = sx + 24 + Math.min(26, Math.abs(ty - sy) * 0.14);
          d = `M ${sx} ${sy} C ${bend} ${sy}, ${bend} ${ty}, ${tx} ${ty}`;
          lx = bend - 4; ly = (sy + ty) / 2;
        } else {
          const ltr = a.x < b.x;
          const sx = ltr ? a.x + a.w : a.x, sy = a.y + a.h / 2;
          const tx = ltr ? b.x : b.x + b.w, ty = b.y + b.h / 2;
          const dx = Math.max(24, Math.abs(tx - sx) * 0.45);
          d = `M ${sx} ${sy} C ${ltr ? sx + dx : sx - dx} ${sy}, ${ltr ? tx - dx : tx + dx} ${ty}, ${tx} ${ty}`;
          lx = (sx + tx) / 2; ly = (sy + ty) / 2;
        }

        const eg = svgEl('g', { class: 'svg-edge' + (inFocus ? '' : ' faded') });
        eg.dataset.from = edge.from;
        eg.dataset.to = edge.to;
        eg.append(
          svgEl('title', {}, `${edge.from} → ${edge.to}${edge.label ? ' · ' + edge.label : ''} (${edge.side})`),
          svgEl('path', {
            d,
            fill: 'none',
            stroke: color,
            'stroke-width': broken ? 2.1 : 1.4,
            'stroke-dasharray': removed ? '4 3' : undefined,
            'marker-end': `url(#${uid}arrow-${marker})`
          })
        );
        edgeLayer.append(eg);
        edgeEls.push(eg);

        if (edge.label && (broken || removed)) {
          const lw = edge.label.length * 5.6 + 10;
          const lg = svgEl('g', { class: 'svg-edge' + (inFocus ? '' : ' faded') });
          lg.dataset.from = edge.from; lg.dataset.to = edge.to;
          lg.append(
            svgEl('rect', { x: lx - lw / 2, y: ly - 7.5, width: lw, height: 15, rx: 7, fill: broken ? '#2c1028' : '#130a36', stroke: color, 'stroke-width': 0.85 }),
            svgEl('text', { x: lx, y: ly + 3, fill: broken ? '#ff8ec9' : '#f4eefe', 'font-size': 8.5, 'font-weight': 600, 'text-anchor': 'middle' }, edge.label)
          );
          labelLayer.append(lg);
          edgeEls.push(lg);
        }
      }

      const previewHover = id => {
        if (!id) {
          svg.classList.remove('dim-edges', 'dim-nodes');
          edgeEls.forEach(e => e.classList.remove('active'));
          for (const el of nodeEls.values()) el.classList.remove('active');
          return;
        }
        const neighbors = new Set([id]);
        svg.classList.add('dim-edges', 'dim-nodes');
        edgeEls.forEach(e => {
          const hit = e.dataset.from === id || e.dataset.to === id;
          e.classList.toggle('active', hit);
          if (hit) { neighbors.add(e.dataset.from); neighbors.add(e.dataset.to); }
        });
        for (const [nid, el] of nodeEls.entries()) el.classList.toggle('active', neighbors.has(nid));
      };

      for (const { x, y, w, h, node } of pos.values()) {
        const focused = (options.focusNodeId && node.id === options.focusNodeId)
          || (!options.focusNodeId && options.focusRegionId && node.region_id === options.focusRegionId);
        const modeActive = isNodeActiveInMode(node);
        const focusActive = !focusSet || focusSet.has(node.id);
        const faded = !modeActive || !focusActive;
        const mv = possibleMove.get(node.id);
        const accent = node.has_issue || node.change === 'removed' ? '#ff4ea8'
          : node.change === 'added' ? '#4ade80'
          : node.change === 'modified' ? '#8c2eff'
          : '#60a5fa';
        const fill = focused ? '#26144d' : node.has_issue ? '#250e28' : '#120a33';
        const g = svgEl('g', { class: 'svg-node' + (faded ? ' faded' : '') });
        g.dataset.nodeId = node.id;
        const moveHint = mv ? `\nPossible move (${mv.dir === 'from' ? 'from' : 'to'} ${mv.peer.path})` : '';
        g.append(svgEl('title', {}, `${node.id}\n${node.path}${node.start_line ? ':' + node.start_line : ''} [${node.component}] · fn ${node.change}${node.signature_changed ? ' · signature changed' : ''}${node.test_support ? ' · test/support' : ''}${moveHint}`));
        g.append(svgEl('rect', { class: 'node-card', x, y, width: w, height: h, rx: 6, fill, stroke: focused ? '#ff0a8c' : accent, 'stroke-width': focused ? 2.2 : 1.15 }));
        g.append(svgEl('rect', { x, y, width: 3.5, height: h, rx: 1.5, fill: accent }));
        const displayLabel = node.label === '<module>' ? 'top-level' : node.label;
        g.append(svgEl('text', { x: x + 10, y: y + 15, fill: '#f4eefe', 'font-size': 10.5, 'font-weight': 600, 'font-family': 'var(--code)' }, clip(displayLabel, 22)));
        const subText = mv
          ? `moved? ${mv.dir === 'from' ? '←' : '→'} ${clip(mv.peer.path.split('/').pop(), 13)}`
          : node.label === '<module>'
            ? `${clip(node.path.split('/').pop(), 15)} · module init`
            : `${clip(node.path.split('/').pop(), 16)} · ${node.change}`;
        g.append(svgEl('text', { x: x + 10, y: y + 28.5, fill: mv ? '#ffd97d' : '#c4b9da', 'font-size': 8.5 }, subText));
        const tag = node.has_issue ? '!' : node.signature_changed ? 'sig Δ' : node.test_support ? 'test' : '';
        if (tag) {
          const tw = tag.length * 5.6 + 8;
          g.append(svgEl('rect', { x: x + w - tw - 5, y: y + 4.5, width: tw, height: 13, rx: 6.5, fill: node.has_issue ? '#4c1238' : '#26144d', stroke: node.has_issue ? '#ff4ea8' : '#8c2eff', 'stroke-width': 0.8 }));
          g.append(svgEl('text', { x: x + w - tw / 2 - 5, y: y + 13.5, fill: node.has_issue ? '#ff8ec9' : '#d8b4fe', 'font-size': 8, 'font-weight': 700, 'text-anchor': 'middle' }, tag));
        }
        g.addEventListener('mouseenter', () => previewHover(node.id));
        g.addEventListener('mouseleave', () => previewHover(null));
        if (node.region_id || node.path) {
          interactive(g, `Inspect ${node.label} in Blast radius`, () => jumpTo({
            pass: 'risk',
            regionId: node.region_id,
            path: node.path,
            startLine: node.start_line || null,
            endLine: node.end_line || node.start_line || null,
            side: (node.sides && node.sides.includes('after')) ? 'after' : 'before',
            label: node.label,
            nodeId: node.id
          }));
        }
        nodeLayer.append(g);
        nodeEls.set(node.id, g);
      }

      if (!activeEdges.length && mode === 'broken') {
        svg.append(svgEl('text', { x: W / 2, y: H - 6, fill: '#6ee7b7', 'font-size': 10, 'text-anchor': 'middle' }, 'No statically bound direct-call contract breaks in this scope.'));
      }
      frame.append(svg);

      const omitted = [];
      if (cf.omitted_callers) omitted.push(`+${cf.omitted_callers} callers`);
      if (cf.omitted_changed) omitted.push(`+${cf.omitted_changed} changed fn`);
      if (cf.omitted_callees) omitted.push(`+${cf.omitted_callees} callees`);
      caption.textContent = (omitted.length ? `Bounded graph (${omitted.join(', ')} omitted; full data in JSON). ` : '')
        + 'Focused layered call graph with stable node positions across Before / After / Broken. Hover or click any function to trace its callers and callees.';
      textHost.append(detail(`Diagram as text (${activeEdges.length} connections)`, el('pre', '', activeEdges.map(e => `${e.from} → ${e.to} [${e.status}; ${e.side}]`).join('\n') || 'No direct-call edges in this filter.')));
    }

    draw();
    return card;
  }

  function buildConformanceTrace() {
    const tr = visuals?.conformance_trace;
    if (!tr || (!tr.intents.length && !tr.criteria.length)) return null;
    const tasks = tr.tasks || [];
    const card = el('section', 'viz-card');
    card.dataset.viz = 'conformance-trace';
    const header = el('div', 'viz-header');
    header.append(
      el('h3', 'viz-title', 'Intent → criteria → tasks → files → findings traceability'),
      el('span', 'kpi-pill violet', `${tr.intents.length} intent · ${tr.criteria.length} criteria · ${tasks.length} tasks · ${tr.files.length} files · ${tr.findings.length} findings`)
    );
    card.append(header);

    const cols = [
      { title: 'INTENTS', x: 14, w: 176, items: tr.intents.map(i => ({ id: i.id, title: i.human_key, sub: i.title, tone: i.approved_reviews ? 'green' : 'violet', action: () => jumpTo({ pass: 'conformance', intentId: i.id }) })) },
      { title: 'CRITERIA', x: 222, w: 204, items: tr.criteria.map(c => ({ id: c.id, title: c.text, sub: `Review: ${c.review_assessment} · Decl: ${c.declared_status}`, tone: c.review_assessment === 'unmet' ? 'danger' : c.declared_status === 'met' ? 'violet' : 'amber', action: () => jumpTo({ pass: 'conformance', criterionId: c.id }) })) },
      { title: 'TASKS', x: 458, w: 204, items: tasks.map(t => ({ id: t.id, title: `${t.label} · ${t.status}`, sub: t.text, tone: t.status === 'done' ? 'green' : 'amber', action: t.criterion_id ? () => jumpTo({ pass: 'conformance', criterionId: t.criterion_id }) : () => jumpTo({ pass: 'conformance', intentId: t.intent_id }) })) },
      { title: 'FILES', x: 694, w: 176, items: tr.files.map(f => ({ id: f.id, title: f.path.split('/').slice(-2).join('/'), sub: f.path, tone: 'blue', action: (f.region_id || f.path) ? () => jumpTo({ pass: 'slop', regionId: f.region_id, path: f.path, filter: 'all' }) : null })) },
      { title: 'FINDINGS', x: 902, w: 164, items: tr.findings.map(f => ({ id: f.id, title: `F${f.number} · ${title(f.severity)}`, sub: f.summary, tone: ['critical', 'high'].includes(f.severity) ? 'danger' : 'amber', action: f.region_id ? () => jumpTo({ pass: f.target_pass, regionId: f.region_id }) : null })) }
    ];
    const maxRows = Math.max(1, ...cols.map(c => c.items.length));
    const W = 1080, NODE_H = 44, GAP_Y = 10, TOP = 42, BOT = 24;
    const H = TOP + maxRows * (NODE_H + GAP_Y) + BOT;
    const svg = svgEl('svg', { class: 'viz-svg', viewBox: `0 0 ${W} ${H}`, role: 'img', 'aria-label': 'Intent to criteria to tasks to files to findings conformance traceability diagram' });
    const pos = new Map();
    for (const col of cols) {
      svg.append(svgEl('text', { x: col.x, y: 19, fill: '#c4b9da', 'font-size': 10, 'font-weight': 700, 'letter-spacing': '0.06em' }, `${col.title} (${col.items.length})`));
      const colH = col.items.length * (NODE_H + GAP_Y) - GAP_Y;
      const startY = TOP + Math.max(0, ((maxRows * (NODE_H + GAP_Y) - GAP_Y) - colH) / 2);
      col.items.forEach((item, idx) => pos.set(item.id, { x: col.x, y: startY + idx * (NODE_H + GAP_Y), w: col.w, h: NODE_H, item }));
    }

    const edgeLayer = svgEl('g');
    const nodeLayer = svgEl('g');
    svg.append(edgeLayer, nodeLayer);
    const edgeEls = [];
    for (const e of tr.edges) {
      const a = pos.get(e.from), b = pos.get(e.to);
      if (!a || !b) continue;
      const ltr = a.x <= b.x;
      const sx = ltr ? a.x + a.w : a.x, sy = a.y + a.h / 2;
      const tx = ltr ? b.x : b.x + b.w, ty = b.y + b.h / 2;
      const gap = Math.abs(tx - sx);
      let d;
      if (gap > 160) {
        const arcY = (sy + ty) / 2 <= H / 2 ? 26 : H - 10;
        d = `M ${sx} ${sy} C ${sx + 40} ${arcY}, ${tx - 40} ${arcY}, ${tx} ${ty}`;
      } else {
        const dx = Math.max(16, gap * 0.45);
        d = `M ${sx} ${sy} C ${ltr ? sx + dx : sx - dx} ${sy}, ${ltr ? tx - dx : tx + dx} ${ty}, ${tx} ${ty}`;
      }
      const isUnmet = e.kind === 'assesses_unmet';
      const isUnknown = e.kind === 'assessment_unknown';
      const isHint = e.kind === 'related_not_verdict';
      const stroke = isUnmet ? '#ff4ea8'
        : isUnknown ? '#ffd166'
        : isHint ? '#8a82a6'
        : e.kind === 'declares' || e.kind === 'declares_task' ? '#8c2eff'
        : e.kind === 'satisfied_by' ? '#4ade80'
        : '#60a5fa';
      const eg = svgEl('g', { class: 'svg-edge' });
      eg.dataset.from = e.from; eg.dataset.to = e.to;
      eg.append(svgEl('title', {}, `${e.from} → ${e.to} (${e.kind})`), svgEl('path', {
        d, fill: 'none', stroke, 'stroke-width': isUnmet ? 2.2 : 1.25,
        'stroke-dasharray': isHint ? '4 4' : undefined
      }));
      edgeLayer.append(eg);
      edgeEls.push(eg);
    }

    const highlight = id => {
      if (!id) { svg.classList.remove('dim-edges'); edgeEls.forEach(e => e.classList.remove('active')); return; }
      svg.classList.add('dim-edges');
      edgeEls.forEach(e => e.classList.toggle('active', e.dataset.from === id || e.dataset.to === id));
    };

    const toneStroke = { danger: '#ff4ea8', amber: '#ffd166', green: '#4ade80', violet: '#8c2eff', blue: '#60a5fa' };
    for (const { x, y, w, h, item } of pos.values()) {
      const stroke = toneStroke[item.tone] || '#8c2eff';
      const g = svgEl('g', { class: 'svg-node' });
      g.append(svgEl('title', {}, `${item.title}\n${item.sub}`));
      g.append(svgEl('rect', { x, y, width: w, height: h, rx: 6, fill: '#120a33', stroke, 'stroke-width': 1.25 }));
      const maxChars = Math.max(12, Math.floor((w - 18) / 6.7));
      g.append(svgEl('text', { x: x + 9, y: y + 18, fill: '#f4eefe', 'font-size': 11, 'font-weight': 600 }, clip(item.title, maxChars)));
      g.append(svgEl('text', { x: x + 9, y: y + 34, fill: '#c4b9da', 'font-size': 9.8 }, clip(item.sub, maxChars + 4)));
      g.addEventListener('mouseenter', () => highlight(item.id));
      g.addEventListener('mouseleave', () => highlight(null));
      if (item.action) interactive(g, `Inspect ${item.title}`, item.action);
      nodeLayer.append(g);
    }

    const frame = el('div', 'viz-frame');
    frame.append(svg);
    card.append(frame);
    const legend = el('div', 'viz-legend');
    for (const [tone, text] of [['violet', 'Declares criterion'], ['green', 'Criterion → task'], ['blue', 'Task → file / file → finding'], ['danger', 'Solid pink: explicit unmet verdict'], ['muted', 'Dashed gray: overlap hint (not a verdict)']]) {
      const item = el('span', 'legend-item');
      item.append(el('span', 'legend-dot ' + tone), document.createTextNode(text));
      legend.append(item);
    }
    card.append(legend);
    const omitted = [];
    if (tr.omitted_criteria) omitted.push(`+${tr.omitted_criteria} criteria`);
    if (tr.omitted_tasks) omitted.push(`+${tr.omitted_tasks} tasks`);
    if (tr.omitted_files) omitted.push(`+${tr.omitted_files} files`);
    if (tr.omitted_findings) omitted.push(`+${tr.omitted_findings} findings`);
    if (omitted.length) card.append(el('p', 'viz-caption', `Bounded trace (${omitted.join(', ')} omitted; full list in Conformance tab).`));
    card.append(detail(`Traceability as text (${tr.edges.length} links)`, el('pre', '', tr.edges.map(e => `${e.from} --[${e.kind}]--> ${e.to}`).join('\n') || 'No traceability links.')));
    return card;
  }

  function renderAuditOverview() {
    const pass = passes.get('anti_slop');
    const overview = $('audit-overview'); overview.replaceChildren(); overview.className = 'overview';
    const count = graph.findings.filter(finding => inPass(finding, 'slop')).length;
    const resolved=graph.findings.filter(item=>inPass(item,'slop') && item.comparison?.status==='resolved').length;
    overview.append(el('h2', '', viewComparison ? `${count-resolved} current audit observation(s) · ${resolved} resolved` : `${count} audit finding${count === 1 ? '' : 's'}`));
    if (viewComparison) overview.append(comparisonOverview());
    overview.append(el('p', 'region-meta', 'Local analysis: atomic-semantic + atomic-audit. No AI execution or network requests.'));
    const treemap = buildComponentTreemap();
    if (treemap) overview.append(treemap);
    const deltaChart = buildMetricDeltaChart();
    if (deltaChart) overview.append(deltaChart);
    overview.append(cardCoverage());
    const checks = graph.nodes.filter(node => node.kind === 'check');
    const completed = checks.filter(node => node.properties.status === 'completed').length;
    const skipped = checks.filter(node => node.properties.status === 'skipped').length;
    const errors = checks.filter(node => node.properties.status === 'error').length;
    const coverage = el('div'); coverage.append(el('p', '', pass.detail), el('pre', '', data.audit_cards.map(card => {
      const own = checks.filter(node => node.properties.rule === card.id);
      return `${card.title}\n${own.filter(node => node.properties.status === 'completed').length} completed; ${own.filter(node => node.properties.status === 'skipped').length} skipped; ${own.filter(node => node.properties.status === 'error').length} errors\n${data.patterns[card.id]}`;
    }).join('\n\n')));
    overview.append(detail(`Audit coverage: ${completed} completed · ${skipped} skipped · ${errors} errors`, coverage));
  }

  function renderSlop() {
    const pass = passes.get('anti_slop');
    const host = $('slop-selection'); host.replaceChildren();
    const entry = fileEntryByKey.get(state.file);
    if (entry) host.append(renderFileSelection(entry, 'slop'));
    else {
      const empty = el('div', 'empty', state.query ? 'No matching file. Clear the search to return to the review.' : pass.status === 'not_applicable' ? pass.detail : 'No anti-slop findings or metric anomalies in this view. Automated signals do not replace verifying domain logic and edge cases.');
      empty.append(button('Browse all files', () => { state.query = ''; $('search').value = ''; state.filter = 'all'; $('region-filter').value = 'all'; render(); }));
      host.append(empty);
    }
  }

  function comparisonOverview() {
    const host=el('div'), direction=el('div','comparison-direction');
    for (const [index,[label,pin]] of [['From · source (after)',viewComparison.from],['To · target (before)',viewComparison.to]].entries()) {
      if (index) direction.append(el('span','direction-arrow','→'));
      const side=el('div');side.append(el('small','',label),el('strong','',pin.view),el('small','',`state ${pin.state.slice(0,12)} · filter ${pin.membership_hash.slice(0,12)}`));direction.append(side);
    }
    host.append(direction);
    const files=el('div','file-comparisons'), table=el('table'), head=el('thead'), heading=el('tr'),body=el('tbody');
    for (const title of ['File state','Before path','After path','Content']) { const th=el('th','',title);th.scope='col';heading.append(th); }
    head.append(heading);table.append(head,body);
    for (const file of viewComparison.files) { const row=el('tr');row.dataset.fileComparison=file.source_ref;row.append(el('td','',title(file.status)),el('td','source-path',file.before_path || '(absent)'),el('td','source-path',file.after_path || '(absent)'),el('td','',title(file.content_status)));body.append(row); }
    files.append(table);host.append(detail(`Recorded file comparison (${viewComparison.files.length})`,files));
    host.append(el('p','muted','New/existing/resolved/changed/unknown describe local rule observations, not whole-program behavioral proof. Missing source coverage is never a resolution.'));
    return host;
  }

  function cardCoverage() {
    const host = el('div', 'card-coverage');
    const table = (label, headings) => {
      const section = el('section'); section.append(el('h3', '', label));
      const grid = el('table'), head = el('thead'), row = el('tr'), body = el('tbody');
      for (const heading of headings) { const cell = el('th', '', heading); cell.scope = 'col'; row.append(cell); }
      head.append(row); grid.append(head, body); section.append(grid); host.append(section);
      return body;
    };
    const auditBody = table('Audit cards — local rule coverage', ['Card', 'Coverage', 'Checks', viewComparison ? 'New / existing / resolved / other' : 'Findings']);
    for (const card of data.audit_cards) {
      const checks = graph.nodes.filter(node => node.kind === 'check' && node.properties.rule === card.id);
      const completed = checks.filter(node => node.properties.status === 'completed').length;
      const skipped = checks.filter(node => node.properties.status === 'skipped').length;
      const errors = checks.filter(node => node.properties.status === 'error').length;
      const status = errors ? 'Error' : completed ? (skipped ? 'Partial' : 'Checked') : skipped ? 'Skipped' : 'Not evaluated';
      const findings = graph.findings.filter(item => item.finding.requirement_or_rule.id === card.id).length;
      const row = el('tr'); row.dataset.cardId = card.id; row.dataset.kind = 'audit';
      const name = el('td'); name.append(cardCallout(card.id, card.title));
      const own=graph.findings.filter(item=>item.finding.requirement_or_rule.id===card.id);
      const totals=viewComparison ? ['new','existing','resolved','other'].map(status=>own.filter(item=>status==='other' ? !['new','existing','resolved'].includes(item.comparison?.status) : item.comparison?.status===status).length).join(' / ') : String(findings);
      row.append(name, el('td', '', status), el('td', '', `${completed} completed · ${skipped} skipped · ${errors} errors`), el('td', '', totals));
      auditBody.append(row);
    }
    const metricBody = table('Metric cards — all recorded observations', ['Card', 'Coverage', viewSnapshot ? 'Recorded snapshot' : 'Before / after', 'Observations']);
    for (const [id, card] of metricCards) {
      const nodes = graph.nodes.filter(node => node.kind === 'metric' && metricId(node) === id);
      const sides = (viewSnapshot ? ['after'] : ['before', 'after']).map(side => {
        const measured = nodes.filter(node => node.properties.observation[side]?.status === 'measured').length;
        const absent = nodes.filter(node => node.properties.observation[side]?.status === 'not_applicable').length;
        return { measured, absent, unavailable: nodes.length - measured - absent };
      });
      const measured = sides.some(side => side.measured), unavailable = sides.some(side => side.unavailable);
      const status = !nodes.length ? 'Not evaluated' : unavailable ? (measured ? 'Partial' : 'Unavailable') : measured ? 'Measured' : 'Not applicable';
      const row = el('tr'); row.dataset.cardId = id; row.dataset.kind = 'metric';
      const name = el('td'); name.append(cardCallout(id, card.title));
      row.append(name, el('td', '', status), el('td', '', sides.map(side => `${side.measured} measured · ${side.absent} N/A · ${side.unavailable} unavailable`).join(' / ')), el('td', '', String(nodes.length)));
      metricBody.append(row);
    }
    host.append(el('p', 'muted', 'Checked means the registered local rules ran, not that the code is defect-free. Unsupported and unavailable cases are never passing results. Counts cover the exact ' + (viewSnapshot ? 'recorded view snapshot.' : 'selected recorded changes.')));
    const panel = detail(`All cards: ${data.audit_cards.length} audits · ${data.metric_cards.length} metrics`, host);
    panel.id = 'card-coverage';
    return panel;
  }

  function renderIntentCard(intent) {
    const card = el('article', 'intent-card');
    const head = el('div', 'intent-card-head');
    if (intent.human_key) head.append(badge(intent.human_key, 'low'));
    if (intent.status) head.append(badge(title(intent.status), intent.status === 'done' ? 'resolved' : 'low'));
    if (intent.priority) head.append(badge('Priority: ' + title(intent.priority), intent.priority === 'high' || intent.priority === 'critical' ? 'high' : 'medium'));
    if (head.childElementCount) card.append(head);
    card.append(el('h3', 'intent-card-title', intent.title || intent.human_key || intent.id));
    if (intent.description) {
      card.append(el('p', 'intent-card-desc', intent.description));
    }
    return card;
  }

  function renderConformanceOverview() {
    const host = $('conformance-overview'); host.replaceChildren(); host.className = 'overview';
    const pass = passes.get('intent_conformance');
    const heading = el('h2', '', 'Intent conformance '); heading.append(badge(title(pass.status), pass.status));
    host.append(heading, el('p', 'region-meta', pass.detail), el('p', '', `${graph.criteria.length} scoped acceptance criterion/criteria`));
    for (const intent of visuals?.conformance_trace?.intents || []) {
      host.append(renderIntentCard(intent));
    }
    if(viewConformance?.scope)host.append(el('p','',`${viewConformance.intents.length} intents explicitly scoped to view ${viewConformance.scope.view}. Scope assignment is not change governance or acceptance approval.`));
    if (viewComparison) {
      const conformance=viewComparison.conformance;
      const changes=conformance?.changes || [];
      host.append(el('p','',`${changes.filter(change=>change.direction==='added_to_after').length} recorded change(s) only in source · ${changes.filter(change=>change.direction==='removed_from_after').length} only in target · ${(conformance?.criteria || []).length} criterion/criteria in scope`));
      const evidence=el('div');
      for(const change of changes) evidence.append(el('p','',`${title(change.direction)} · ${change.hash} · governing intent: ${change.intent_context.status}`));
      for(const note of conformance?.diagnostics || []) evidence.append(el('p','muted',note));
      if(evidence.childElementCount)host.append(detail('Recorded membership and governance evidence',evidence));
    }
    else if(viewConformance?.diagnostics.length)host.append(detail('View intent scope notes',el('pre','',viewConformance.diagnostics.join('\n'))));
    const trace = buildConformanceTrace();
    if (trace) host.append(trace);
  }

  function renderCriteria() {
    const host = $('criteria'); host.replaceChildren();
    const intent=intentCatalog.get(state.intent);
    const criterion = graph.criteria.find(item => item.id === state.criterion);
    if(intent) {
      host.append(renderIntentCard(intent));
      host.append(el('p','region-meta',intent.scoped?`View-scoped intent · ${intent.view} · ${intent.status} · ${intent.source_kind}`:'Recorded change-linked context; no explicit target-view assignment is implied.'));
      if(intent.definition_error)host.append(el('p','empty',intent.definition_error));
      if(!criterion) {host.append(el('p','empty','No acceptance criteria are available for this scoped intent. Define criteria on the intent to review them here; no acceptance verdict is inferred.'));return;}
    }
    if (!criterion) { host.append(el('p', 'empty', 'No scoped criterion assessment is available. File overlap and author completion claims are not acceptance evidence.')); return; }
    const article = el('article', 'criterion'), heading = el('div', 'criterion-title');
    heading.append(badge('Review: ' + title(criterion.review_assessment), criterion.review_assessment), badge('Author declared: ' + criterion.declared_status, 'declared'));
    if(acceptedFor(criterion.id).length)heading.append(badge('Accepted degradation','changed'));
    article.append(heading, el('h2', '', criterion.text), el('small', '', `Criterion ${criterion.id}`), el('small', '', `Intent ${criterion.intent}`));
    article.append(detail('Criteria source and authentication', el('pre', '', viewConformance ? `Definition hash: ${criterion.source_hash}\nRecorded view definitions are preferred; any current-vault fallback is labelled context only. Recorded author verification claims are not independently re-executed or authenticated acceptance proof.` : `Current source hash: ${criterion.source_hash}\nCurrent intent definitions are source-hashed context, not authenticated historical criteria. A report-local judgment is not independent signed approval.`)));
    if(viewConformance) {
      const compared=viewConformance.criteria.find(item=>item.id===criterion.id);
      for(const [label,declaration] of [['Target · before',compared?.before],[viewSnapshot?'Recorded view · '+viewSnapshot.view:'Source · after',compared?.after],['Current vault · context only',compared?.current_context]]) {
        if(!declaration)continue;
        const section=el('section','criterion-declaration');
        section.append(el('h3','',label),el('p','',declaration.text),el('p','region-meta',`Author declared: ${declaration.status} · ${declaration.source_kind} · ${declaration.view || 'not a pinned historical view'} · ${declaration.path} · ${declaration.source_hash}`));
        if(declaration.verified_by || declaration.evidence)section.append(el('p','',`Declared verifier: ${declaration.verified_by || 'not supplied'} · Evidence claim (not executed): ${declaration.evidence || 'not supplied'}`));
        if(declaration.verifications?.length || declaration.required_kinds?.length)section.append(detail('Recorded verification claims — not independently authenticated or executed',el('pre','',JSON.stringify({required_kinds:declaration.required_kinds,verifications:declaration.verifications},null,2))));
        for(const task of declaration.tasks) {
          section.append(el('p','',`Task ${task.id} · ${task.status}: ${task.text}`));
          const links=el('div','callouts');
          for(const file of task.files) {
            const references=file.comparisons.flatMap(file=>regions.filter(region=>region.change===file.source_ref));
            if(!references.length)links.append(el('span','muted',`${file.path}: ${title(file.coverage)}`));
            else links.append(button(file.path+' · recorded file evidence',()=>{state.criterionRegion=references[0].id;renderCriteria();},'card-callout'));
          }
          section.append(links);
        }
        article.append(section);
      }
    }
    host.append(article);
    const acceptance=acceptanceBlock(criterion.id);if(acceptance)host.append(acceptance);
    for (const number of criterion.findings) {
      host.append(findingBlock(number));
      const links = el('div', 'callouts');
      for (const region of regions.filter(region => region.findings.includes(number))) links.append(button(region.path + ' · ' + location(region), () => { state.criterionRegion = region.id; renderCriteria(); }, 'card-callout'));
      host.append(links);
    }
    if (!criterion.findings.length) host.append(el('p', 'empty', 'No numbered findings are mapped to this criterion. This is not an automatic passing assessment.'));
    if(viewConformance) {
      const related=graph.findings.filter(finding=>finding.related_criteria.includes(criterion.id) && !criterion.findings.includes(finding.number));
      if(related.length) {
        const body=el('div');body.append(el('p','muted','Engineering findings in declared task files are review context, not inferred criterion failures.'));
        for(const finding of related) body.append(findingBlock(finding.number));
        host.append(detail(`Related engineering findings (${related.length}) — not acceptance verdicts`,body));
      }
    }
    const source = regions.find(region => region.id === state.criterionRegion);
    if (source) host.append(detail('Source-region measurements & cards', metricTable(source)), sourceViewer(source));
  }

  function renderRiskOverview() {
    const host = $('risk-overview'); host.replaceChildren(); host.className = 'overview';
    if (!risk) { host.append(el('p', 'empty', 'No risk assessment was supplied for this scope.')); return; }
    const assessment = risk.assessment;
    const heading = el('h2', 'outcome'); heading.append(el('span', '', viewSnapshot ? 'Change risk not assessed — view snapshot' : assessment.rating === 'not_applicable' ? 'Code risk not applicable' : title(assessment.rating) + ' estimated review risk'), document.createTextNode(' '), badge(title(assessment.coverage) + ' coverage', assessment.coverage));
    host.append(heading, el('p', '', `Confidence: ${title(assessment.confidence)}. ${assessment.rationale}`));
    const gauges = buildRiskGauges();
    if (gauges) host.append(gauges);
    const rules = el('div');
    for (const rule of risk.model?.rules || []) {
      const row = el('div', 'risk-rule'); row.append(badge(title(rule.level), rule.level), document.createTextNode(' ' + rule.reason), cardCallout(rule.id, rule.id));
      rules.append(row);
    }
    const lead = risk.model?.rules[0];
    if (lead) host.append(el('p', '', lead.reason));
    if (rules.childElementCount) host.append(detail(`Triggered risk rules (${rules.childElementCount})`, rules));
    const facts = risk.model?.facts;
    if (facts) host.append(definition([
      ['Changed functions', `${shown(facts.production_functions)} production; ${shown(facts.test_support_functions)} test/support`],
      ['Observed current bound consumers', `${shown(facts.observed_production_callers)} production; ${shown(facts.observed_test_support_callers)} test/support`],
      ['Production consumers of modified existing declarations', shown(facts.existing_production_callers)],
      ['Unresolved expressions', `${shown(facts.unresolved_references)} — excluded from bound-caller counts`]
    ]));
    const checks = risk.impact.reduce((count, report) => count + report.checked_call_contracts, 0);
    host.append(el('p', 'muted', `${checks} source call-contract checks. Availability/access/arity checks do not prove type, runtime or executed-test correctness.`));
    host.append(detail(`Coverage limits (${assessment.limitations.length})`, el('pre', '', assessment.limitations.join('\n'))));
  }

  function renderRisk() {
    const selected = $('risk-selection'); selected.replaceChildren();
    const entry = fileEntryByKey.get(state.file);
    if (entry) {
      selected.append(renderFileSelection(entry, 'risk'));
      const focused = buildCallFlowDiagram({
        focusNodeId: state.focus?.fileKey === entry.key ? state.focus.nodeId : null,
        focusRegionId: state.focus?.fileKey === entry.key ? state.focus.regionId : null,
        compact: true
      });
      if (focused) selected.append(focused);
    }
    else selected.append(el('p', 'empty', 'No located impact evidence in this selection. Missing or unresolved relationships are not fabricated callers.'));
  }

  function renderSummary() {
    if(decision) {
      const host=$('summary-decision');host.className='overview';
      host.append(el('h2','','Attested review decision'),el('p','',`Evidence readiness: ${title(decision.readiness)} · User insertion disposition: ${title(decision.disposition)}`),el('p','muted',`Accountable signer: ${decision.signer}. This records explicit evaluation and accepted risks, not a clean-code or independent-approval claim.`),el('p','source-path',`Review ${decision.id} · Report ${decision.report_hash}`));
      for(const pass of decision.evaluation.passes) {
        const row=el('section','criterion-declaration');row.dataset.passEvaluation=pass.pass;
        row.append(el('h3','',title(pass.pass)+' · '+title(pass.disposition)),el('p','',pass.rationale));
        host.append(row);
      }
      const issues=el('div');
      for(const issue of decision.issues) {
        const acceptance=degradationAcceptances.get(issue.id),row=el('article','finding');
        row.dataset.reviewIssue=issue.id;
        row.append(el('h3','',title(issue.pass)+' · '+issue.summary),badge(acceptance?'Accepted degradation':issue.waivable?'Not accepted':'Not waivable',acceptance?'changed':'high'),el('p','source-path',issue.id),el('p','',acceptance?.rationale || 'No acceptance of this issue was attested.'));
        for(const entry of issue.evidence)row.append(el('p','source-path',entry));
        for(const entry of acceptance?.evidence || [])row.append(el('p','source-path','Acceptance evidence: '+entry));
        if(acceptance?.follow_up)row.append(el('p','','Follow-up: '+acceptance.follow_up));
        issues.append(row);
      }
      host.append(detail(`Outstanding evidence and explicit dispositions (${decision.issues.length})`,issues));
    }
    renderSummaryHero();
    const actions = $('summary-actions');
    for (const [section, label] of [['slop', 'Review audit findings'], ['conformance', 'Review conformance'], ['risk', 'Review blast radius']]) {
      const control = button(label, () => { activate(section); $('tab-' + section).focus(); });
      control.dataset.section = section; actions.append(control);
    }
    // The report is immutable. Build report-wide tables once instead of
    // rebuilding them whenever a different file or region is selected.
    renderAuditOverview();
    renderConformanceOverview();
    renderRiskOverview();
  }

  function render() {
    for (const name of sections) {
      const active = state.pass === name;
      $('tab-' + name).setAttribute('aria-selected', String(active));
      $('tab-' + name).tabIndex = active ? 0 : -1;
      $('panel-' + name).hidden = !active;
    }
    const summary = state.pass === 'summary';
    $('workspace').dataset.summary = String(summary);
    $('review-toolbar').hidden = summary;
    $('file-navigation').hidden = summary;
    $('card-inspector').hidden = summary;
    if (summary) return;
    $('region-filter').parentElement.hidden = state.pass !== 'slop';
    $('search-title').textContent = state.pass === 'conformance' ? 'Find an intent or criterion' : 'Find a file';
    $('search').placeholder = state.pass === 'conformance' ? 'Intent title, ID, criterion or F-number' : state.pass === 'risk' ? 'Caller, callee, file or F-number' : 'Path, function, metric, audit or F-number';
    $('file-navigation').setAttribute('aria-label',state.pass==='conformance'?'View intents and acceptance criteria':'Files');
    $('file-drawer-label').textContent=state.pass==='conformance'?'Choose an intent or criterion':'Choose a file';
    renderNavigation();
    if (state.pass === 'slop') renderSlop();
    else if (state.pass === 'conformance') renderCriteria();
    else renderRisk();
  }
  const mobileFiles = matchMedia('(max-width:700px)');
  function closeMobileFiles() { if (mobileFiles.matches) $('file-drawer').open = false; }
  function resizeNavigation() { $('file-drawer').open = !mobileFiles.matches; }
  mobileFiles.addEventListener('change', resizeNavigation);
  resizeNavigation();
  function activate(name, overrideFile = null, overrideFocus = undefined) {
    if (state.pass in rememberedFiles) {
      rememberedFiles[state.pass] = state.file;
      rememberedFocus[state.pass] = state.focus;
    }
    state.pass = name;
    state.file = overrideFile || rememberedFiles[name] || null;
    state.focus = overrideFocus !== undefined ? overrideFocus : (rememberedFocus[name] || null);
    render();
    window.scrollTo(0, 0);
  }
  for (const name of sections) $('tab-' + name).addEventListener('click', () => activate(name));
  document.querySelector('.pass-tabs').addEventListener('keydown', event => {
    const index = sections.indexOf(state.pass);
    const next = event.key === 'ArrowRight' ? (index + 1) % sections.length : event.key === 'ArrowLeft' ? (index + sections.length - 1) % sections.length : event.key === 'Home' ? 0 : event.key === 'End' ? sections.length - 1 : null;
    if (next === null) return;
    event.preventDefault(); activate(sections[next]); $('tab-' + sections[next]).focus();
  });
  $('search').addEventListener('input', event => { state.query = event.target.value; render(); });
  $('region-filter').addEventListener('change', event => { state.filter = event.target.value; state.file = null; state.focus = null; render(); });
  $('card-picker').addEventListener('change', event => { if (event.target.value) showCard(event.target.value); });
  for (const [label, cards] of [['Audit cards', auditCards], ['Metric cards', metricCards], ['Triggered risk rules', riskRules]]) {
    const group = el('optgroup'); group.label = label;
    for (const [id, card] of cards) { const option = el('option', '', card.title || id); option.value = id; group.append(option); }
    $('card-picker').append(group);
  }
  const root = viewComparison ? viewComparison.source_ref.split(':').pop() : viewSnapshot ? viewSnapshot.source_ref.split(':').pop() : report.selected_roots[0] || '';
  $('report-title').textContent = viewComparison ? viewComparison.from.view+' → '+viewComparison.to.view : viewSnapshot ? 'View review · ' + viewSnapshot.view : report.selected_roots.length === 1 ? 'Review ' + root.slice(0, 12) : `Review ${report.selected_roots.length} selected changes`;
  if (viewComparison) for (const [value,label] of [['new','New audit findings'],['existing','Existing audit findings'],['resolved','Resolved audit findings'],['uncertain','Changed / unknown findings']]) { const option=el('option','',label);option.value=value;$('region-filter').append(option); }
  if (viewSnapshot) {
    $('region-filter').value = 'all';
    $('region-filter').querySelector('option[value="changed"]').disabled = true;
  }
  document.title = $('report-title').textContent + ' · Atomic';
  $('report-scope').append(document.createTextNode(graph.scope.view + ' · '), el('span', 'scope-state', `state ${graph.scope.view_state.slice(0, 12)} · `), document.createTextNode('not signed approval'));
  if (viewSnapshot) $('report-scope').append(document.createTextNode(` · filter ${viewSnapshot.membership_hash.slice(0,12)} · ${viewSnapshot.file_count} live recorded paths`));
  const slopCount = graph.findings.filter(item => inPass(item, 'slop')).length;
  $('slop-status').textContent = `${slopCount} ${slopCount === 1 ? 'finding' : 'findings'} · ${title(passes.get('anti_slop').status)}`;
  $('conformance-status').textContent = title(passes.get('intent_conformance').status);
  $('risk-status').textContent = risk ? `${title(risk.assessment.rating)} · ${title(risk.assessment.coverage)}` : 'Unavailable';
  $('provenance').append(el('h2', '', 'Recorded review scope'), el('pre', '', JSON.stringify(graph.scope, null, 2)), el('h3', '', 'Scope notes'), el('pre', '', [...graph.diagnostics, ...report.warnings].join('\n')), el('p', '', 'Additional source snapshots are bounded exports from this recorded scope. Working-copy bytes are never substituted. Keep this artifact private if its source/evidence is sensitive.'));
  if (typeof DecompressionStream !== 'function') $('download').textContent = 'Download JSON.gz';
  else if(decision)$('download').textContent='Download attested JSON';
  $('download').addEventListener('click', async () => {
    const control = $('download'), label = control.textContent;
    control.disabled = true; control.textContent = 'Preparing JSON…';
    try {
      const bytes = Uint8Array.from(atob(data.report_archive.data), character => character.charCodeAt(0));
      let blob = new Blob([bytes], { type: 'application/gzip' }), extension = '.json.gz';
      if (typeof DecompressionStream === 'function') {
        blob = await new Response(blob.stream().pipeThrough(new DecompressionStream('gzip'))).blob();
        extension = '.json';
      }
      const url = URL.createObjectURL(blob);
      const link = el('a'); link.href = url; link.download = 'atomic-review-' + (root.slice(0, 12).replace(/[^a-z0-9]/gi, '') || 'report') + extension;
      document.body.append(link); link.click(); link.remove(); setTimeout(() => URL.revokeObjectURL(url), 0);
    } catch (error) {
      control.title = 'Could not restore JSON archive: ' + error.message;
      control.textContent = 'Download failed';
      control.disabled = false;
      return;
    }
    control.disabled = false; control.textContent = label;
  });
  renderSummary();
  render();
})();
