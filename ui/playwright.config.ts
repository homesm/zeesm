import { defineConfig } from '@playwright/test';
export default defineConfig({testDir:'tests',timeout:30000,workers:1,reporter:[['list'],['json',{outputFile:process.env.ZEESM_RESULTS??'test-results/results.json'}]],use:{headless:true,trace:'retain-on-failure',screenshot:'only-on-failure'}});
