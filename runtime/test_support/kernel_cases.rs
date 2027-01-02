//! The one set of inputs that compares a vector kernel with its scalar twin.

/// The widest vector of any kernel, in bytes.
const WIDEST: usize = 32;

/// Call `check` with a run of one class and the same run with one element of
/// another class. `classes` holds one element of each class the kernel branches
/// on. The cases are each length from zero to past two of the widest vectors, at
/// each alignment in one, with the other element at each position. The two runs
/// have different alignments. The interpreter of Miri is too slow for each
/// alignment, and it checks the bounds of each load: it runs the first alignment.
pub fn for_each_case<T: Copy + PartialEq>(classes: &[T], mut check: impl FnMut(&[T], &[T])) {
    let lanes = WIDEST / size_of::<T>();
    let longest = 2 * lanes + 3;
    let alignments = if cfg!(miri) { 1 } else { lanes };
    for &fill in classes {
        let uniform = vec![fill; lanes + longest];
        let mut planted = uniform.clone();
        for start in 0..alignments {
            let other = (start + 1) % lanes;
            for len in 0..=longest {
                let uniform = &uniform[other..other + len];
                check(uniform, &planted[start..start + len]);
                for &plant in classes.iter().filter(|&&plant| plant != fill) {
                    for at in start..start + len {
                        planted[at] = plant;
                        check(uniform, &planted[start..start + len]);
                        planted[at] = fill;
                    }
                }
            }
        }
    }
}
