# Property tests

A property of [the skill's section 3](../SKILL.md#3-property-tests) goes in the crate's `tests/it/`, or in the module's unit tests when the code it checks is not public, through the module's interface like any test. The crate takes `proptest.workspace = true` under `[dev-dependencies]`, with a comment naming the property. `.cargo/config.toml` fixes the seed (`PROPTEST_RNG_SEED=0`) and turns off failure files, so every run checks the same 256 cases.

The generator decides what the property can find:

- **It covers the whole domain the rule claims.** `any::<String>()` leaves out control characters, so a printer of keys is given strings of `any::<char>()` (`any_text` in `edit.rs`).
- **It reaches the breaking inputs often, not by luck.** Weight the arms of `prop_oneof!` (`prop_oneof![8 => near, 1 => any::<char>()]`) toward the inputs a wrong implementation confuses, and keep an arm of anything. A `prop::sample::select` pool holds the spellings that matter (another case, another encoding, a loopback name inside a longer label), as `url_host` in `template/tests.rs` does, and short collections (`0..8`) make cases differ in content rather than length.
- **Inputs where an oracle knowingly differs from the rule are skipped and covered by rows.** When the other implementation is wider or narrower than the spec on a known set of inputs (a parser that also reads surrounding whitespace, one that cannot parse a form the spec allows), the property skips them, its doc comment names them and why, and a row of a literal table covers each.

Before the property is done, show that it is worth its run time:

1. **Run it at the fixed seed.** It passes in a fraction of a second like any test (nextest prints the time). When it is slower, draw smaller inputs before you lower the cases.
2. **Explore once.** Run it with a random seed and 10,000 cases, and name the seed in the commit:

   ```sh
   seed=$RANDOM; echo "seed=$seed"
   PROPTEST_RNG_SEED=$seed PROPTEST_CASES=10000 cargo xtask test -p pandra-config --test it -E 'test(=edit::a_printed_key_reads_back)'
   ```

   A counterexample it finds (proptest prints the minimal failing input) becomes a named row of a literal table, seen failing, before the fix: `a_key_with_control_characters_is_printed_escaped` holds the ones the key property found.
3. **Show it tells.** List the plausible wrong implementations that the existing tests let through, and run each under `mutate` ([section 4 of the skill](../SKILL.md#4-show-that-each-test-fails)): first with the other tests of the crate (`-E 'all() - test(=<property>)'`), where it must survive, then with the property alone, where it must be caught; that run also shows the mutation compiles. Then run it across the seeds 0 to 19, with this command after the `--`:

   ```sh
   sh -c 'n=0; for seed in $(seq 0 19); do PROPTEST_RNG_SEED=$seed cargo xtask test -p pandra-config --test it -E "test(=edit::a_printed_key_reads_back)" >/dev/null 2>&1; [ $? -eq 100 ] && n=$((n+1)); done; echo "caught at $n of 20 seeds"; [ "$n" -ne 20 ]'
   ```

   The command fails, and `mutate` reports the mutation caught, only when all 20 seeds catch it; a seed whose build fails (cargo exits 101, not 100) does not count. A mutation caught at some seeds only means the generator reaches the breaking input by luck, so weight it toward that input and measure again. A property that catches no mutation the rows miss is deleted, and the rows stay.
