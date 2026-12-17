pub mod command {
    mod darwin {
        pub struct Child;

        impl Child {
            pub fn output(self) -> std::io::Result<()> {
                Ok(())
            }
        }
    }

    pub use darwin::Child;
}
