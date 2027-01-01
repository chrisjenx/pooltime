# How these pictures are made

All data is made up. Run from the repository's root; the pictures land in a folder of your choice.

1. Today's page: copy `today_full_list.rs` into the tests as its head says, and run it with `REDESIGN=<today folder>`.
2. The new page and the pictures: `python3 final.py <out folder> <today folder>` (needs Google Chrome; `term.py` names its path).
   `design.py` holds the new screens as text, `mocks.py` the rows and rules they are made of, `today.py` turns single
   screens of step 1 into pictures.

`real_view_shots.rs` does the same as step 1 with the built `pooltime view` against an in-process fleet server (its head says
how). Its screens showed the same page as step 1.
