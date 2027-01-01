// Export zigbee-herdsman's MIT-licensed ZCL cluster definitions as compact JSON.
// Usage: node --experimental-transform-types export_herdsman_clusters.mjs <definition dir copy> <commit> > zcl/clusters.json
// The definition directory must be a copy whose relative imports end in ".ts".
import {pathToFileURL} from "node:url";
const [dir, commit] = process.argv.slice(2);
const {Clusters} = await import(pathToFileURL(`${dir}/cluster.ts`).href);
const {DataType, BuffaloZclDataType} = await import(pathToFileURL(`${dir}/enums.ts`).href);
const typeName = (t) => t;
const parameters = (list) => (list ?? []).map((p) => ({name: p.name, type: typeName(p.type)}));
const out = [];
for (const cluster of Object.values(Clusters)) {
    if (cluster.manufacturerCode !== undefined || cluster.ID >= 0xfc00) continue;
    const attributes = Object.values(cluster.attributes ?? {})
        .filter((a) => a.manufacturerCode === undefined)
        .map((a) => ({id: a.ID, name: a.name, type: typeName(a.type), ...(a.write ? {write: true} : {}), ...(a.report ? {report: true} : {}), ...(a.min !== undefined ? {min: a.min} : {}), ...(a.max !== undefined ? {max: a.max} : {})}))
        .sort((x, y) => x.id - y.id);
    const commands = Object.values(cluster.commands ?? {})
        .filter((c) => c.manufacturerCode === undefined)
        .map((c) => ({id: c.ID, name: c.name, parameters: parameters(c.parameters)}))
        .sort((x, y) => x.id - y.id);
    const responses = Object.values(cluster.commandsResponse ?? {})
        .filter((c) => c.manufacturerCode === undefined)
        .map((c) => ({id: c.ID, name: c.name, parameters: parameters(c.parameters)}))
        .sort((x, y) => x.id - y.id);
    out.push({id: cluster.ID, name: cluster.name, attributes, commands, responses});
}
out.sort((x, y) => x.id - y.id);
const typeNames = Object.fromEntries([...Object.entries(DataType), ...Object.entries(BuffaloZclDataType)].filter(([k]) => isNaN(Number(k))).map(([k, v]) => [v, k]));
process.stdout.write(JSON.stringify({source: {repository: "https://github.com/Koenkk/zigbee-herdsman", commit, path: "src/zspec/zcl/definition/cluster.ts", license: "MIT", copyright: "Copyright (c) 2018 Koen Kanters"}, types: typeNames, clusters: out}, null, 1) + "\n");
