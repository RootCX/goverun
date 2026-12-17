FROM maven:3.9-eclipse-temurin-21@sha256:99e61abcff91a9b1333463bd8451fb18495d6eba9250ac66a338b518f8278320 AS build
WORKDIR /src
COPY pom.xml .
COPY Support.java src/main/java/demo/Support.java
RUN --mount=type=cache,target=/root/.m2 mvn -B -q compile dependency:copy-dependencies -DincludeScope=runtime

FROM eclipse-temurin:21-jre@sha256:29a28010cbba870b62ada5c495c258393aef8476c9ba886059de4901024bbd6b
WORKDIR /app
COPY --from=build /src/target/classes ./classes
COPY --from=build /src/target/dependency ./lib
USER 65532:65532
ENTRYPOINT ["java", "-Xmx128m", "-XX:ActiveProcessorCount=2", "-cp", "classes:lib/*", "demo.Support"]
