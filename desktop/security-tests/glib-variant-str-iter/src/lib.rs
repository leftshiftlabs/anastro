#[cfg(test)]
mod tests {
    use glib::{Variant, prelude::*};

    fn strings() -> Variant {
        Variant::array_from_iter::<String>(
            ["zero", "one", "two", "three", "four"]
                .into_iter()
                .map(|value| value.to_variant()),
        )
    }

    #[test]
    fn rustsec_2024_0429_iterator_methods_keep_the_out_pointer() {
        let variant = strings();

        let mut iter = variant.array_iter_str().unwrap();
        assert_eq!(iter.next(), Some("zero"));

        let mut iter = variant.array_iter_str().unwrap();
        assert_eq!(iter.nth(2), Some("two"));

        let iter = variant.array_iter_str().unwrap();
        assert_eq!(iter.last(), Some("four"));

        let mut iter = variant.array_iter_str().unwrap();
        assert_eq!(iter.next_back(), Some("four"));

        let mut iter = variant.array_iter_str().unwrap();
        assert_eq!(iter.nth_back(2), Some("two"));

        let empty = Variant::array_from_iter::<String>(std::iter::empty());
        let mut iter = empty.array_iter_str().unwrap();
        assert_eq!(iter.next(), None);
        assert_eq!(iter.next_back(), None);
    }
}
